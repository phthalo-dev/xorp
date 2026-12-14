//! "Who's using it now" lists: rank guests by current CPU, memory, storage
//! and network use. Pure; no GPUI.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use proxmox_api::{Resource, StorageVolume};

/// How many rows a list shows before "show all".
const TOP_N: usize = 5;

#[derive(Debug, Clone, PartialEq)]
pub enum WhoLabel {
    Guest { vmid: u32, name: String },
    Backups,
    Other,
    OtherNodes,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhoRow {
    pub label: WhoLabel,
    pub value: f64,
    /// The guest's allocation (cores, bytes) where one applies.
    pub of: Option<f64>,
    /// True when the value is allocated size rather than measured use.
    pub allocated: bool,
}

/// A poll's per-guest cumulative `(netin, netout)` byte counters.
#[derive(Debug, Clone)]
pub struct NetSample {
    pub at: Instant,
    pub counters: BTreeMap<u32, (u64, u64)>,
}

struct RunningGuest<'a> {
    vmid: u32,
    name: &'a Option<String>,
    res: &'a Resource,
}

fn running_guests<'a>(node: &str, resources: &'a [Resource]) -> Vec<RunningGuest<'a>> {
    resources
        .iter()
        .filter_map(|r| match r {
            Resource::Guest {
                vmid,
                node: n,
                name,
                status,
                ..
            } if n == node && status == "running" => Some(RunningGuest {
                vmid: *vmid,
                name,
                res: r,
            }),
            _ => None,
        })
        .collect()
}

fn guest_label(vmid: u32, name: &Option<String>) -> WhoLabel {
    WhoLabel::Guest {
        vmid,
        name: match name {
            Some(n) if !n.is_empty() => n.clone(),
            _ => vmid.to_string(),
        },
    }
}

/// Value descending, then vmid ascending; grouped rows keep their order after.
fn sort_guest_rows(rows: &mut [WhoRow]) {
    rows.sort_by(|a, b| {
        let vm = |r: &WhoRow| match r.label {
            WhoLabel::Guest { vmid, .. } => vmid,
            _ => u32::MAX,
        };
        b.value
            .partial_cmp(&a.value)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(vm(a).cmp(&vm(b)))
    });
}

pub fn cpu_who(node: &str, resources: &[Resource]) -> Vec<WhoRow> {
    let mut rows: Vec<WhoRow> = running_guests(node, resources)
        .into_iter()
        .filter_map(|g| match g.res {
            Resource::Guest {
                cpu: Some(cpu),
                maxcpu,
                ..
            } => Some(WhoRow {
                label: guest_label(g.vmid, g.name),
                value: cpu * f64::from(maxcpu.unwrap_or(1)),
                of: maxcpu.map(f64::from),
                allocated: false,
            }),
            _ => None,
        })
        .collect();
    sort_guest_rows(&mut rows);
    rows
}

pub fn memory_who(node: &str, resources: &[Resource]) -> Vec<WhoRow> {
    let mut rows: Vec<WhoRow> = running_guests(node, resources)
        .into_iter()
        .filter_map(|g| match g.res {
            Resource::Guest {
                mem,
                memhost,
                maxmem,
                ..
            } => (*memhost).or(*mem).map(|v| WhoRow {
                label: guest_label(g.vmid, g.name),
                value: v as f64,
                of: maxmem.map(|m| m as f64),
                allocated: false,
            }),
            _ => None,
        })
        .collect();
    sort_guest_rows(&mut rows);
    rows
}

/// `Some((assigned, total))` only when running guests' `maxmem` exceeds the
/// node's total memory.
pub fn overcommit(node: &str, resources: &[Resource], node_total: u64) -> Option<(u64, u64)> {
    let assigned: u64 = running_guests(node, resources)
        .iter()
        .map(|g| match g.res {
            Resource::Guest { maxmem, .. } => maxmem.unwrap_or(0),
            _ => 0,
        })
        .sum();
    (assigned > node_total).then_some((assigned, node_total))
}

pub fn storage_who(node: &str, volumes: &[StorageVolume], resources: &[Resource]) -> Vec<WhoRow> {
    // vmid -> (node, name) for every guest in the cluster.
    let guests: HashMap<u32, (&str, &Option<String>)> = resources
        .iter()
        .filter_map(|r| match r {
            Resource::Guest {
                vmid,
                node: n,
                name,
                ..
            } => Some((*vmid, (n.as_str(), name))),
            _ => None,
        })
        .collect();

    // (bytes, any volume fell back to allocated size)
    let mut per_guest: BTreeMap<u32, (u64, bool)> = BTreeMap::new();
    let mut backups: Option<(u64, bool)> = None;
    let mut other: Option<(u64, bool)> = None;
    let mut other_nodes: Option<(u64, bool)> = None;

    fn add(slot: &mut (u64, bool), bytes: u64, alloc: bool) {
        slot.0 += bytes;
        slot.1 |= alloc;
    }

    for v in volumes {
        let (bytes, alloc) = match (v.used, v.size) {
            (Some(u), _) => (u, false),
            (None, Some(s)) => (s, true),
            (None, None) => (0, false),
        };
        if v.content == "backup" {
            add(backups.get_or_insert((0, false)), bytes, alloc);
            continue;
        }
        let counts = matches!(v.content.as_str(), "images" | "rootdir");
        match (v.vmid, counts) {
            (Some(vmid), true) => match guests.get(&vmid) {
                Some((n, _)) if *n == node => {
                    add(per_guest.entry(vmid).or_insert((0, false)), bytes, alloc)
                }
                Some(_) => add(other_nodes.get_or_insert((0, false)), bytes, alloc),
                None => add(other.get_or_insert((0, false)), bytes, alloc),
            },
            _ => add(other.get_or_insert((0, false)), bytes, alloc),
        }
    }

    let mut rows: Vec<WhoRow> = per_guest
        .into_iter()
        .map(|(vmid, (bytes, allocated))| WhoRow {
            label: guest_label(vmid, guests.get(&vmid).map_or(&None, |g| g.1)),
            value: bytes as f64,
            of: None,
            allocated,
        })
        .collect();
    sort_guest_rows(&mut rows);
    for (label, slot) in [
        (WhoLabel::Backups, backups),
        (WhoLabel::Other, other),
        (WhoLabel::OtherNodes, other_nodes),
    ] {
        if let Some((bytes, allocated)) = slot {
            rows.push(WhoRow {
                label,
                value: bytes as f64,
                of: None,
                allocated,
            });
        }
    }
    rows
}

/// Network rate (bytes/s, in + out) per running guest between two samples.
pub fn net_who(
    prev: &NetSample,
    now: &NetSample,
    node: &str,
    resources: &[Resource],
) -> Vec<WhoRow> {
    let secs = now.at.saturating_duration_since(prev.at).as_secs_f64();
    if secs <= 0.0 {
        return Vec::new();
    }
    let mut rows: Vec<WhoRow> = running_guests(node, resources)
        .into_iter()
        .filter_map(|g| {
            let (pi, po) = *prev.counters.get(&g.vmid)?;
            let (ni, no) = *now.counters.get(&g.vmid)?;
            if ni < pi || no < po {
                return None; // counter reset: the guest rebooted
            }
            Some(WhoRow {
                label: guest_label(g.vmid, g.name),
                value: ((ni - pi) + (no - po)) as f64 / secs,
                of: None,
                allocated: false,
            })
        })
        .collect();
    sort_guest_rows(&mut rows);
    rows
}

/// The first five rows, or all of them.
pub fn top(rows: &[WhoRow], show_all: bool) -> &[WhoRow] {
    if show_all {
        rows
    } else {
        &rows[..rows.len().min(TOP_N)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proxmox_api::GuestKind;
    use std::time::Duration;

    fn guest(vmid: u32, node: &str, status: &str) -> Resource {
        Resource::Guest {
            kind: GuestKind::Qemu,
            vmid,
            node: node.into(),
            name: Some(format!("g{vmid}")),
            status: status.into(),
            template: false,
            cpu: Some(0.0),
            maxcpu: Some(1),
            mem: None,
            maxmem: None,
            memhost: None,
            disk: None,
            maxdisk: None,
            netin: None,
            netout: None,
        }
    }

    fn with(mut r: Resource, f: impl FnOnce(&mut Resource)) -> Resource {
        f(&mut r);
        r
    }

    fn set_cpu(r: &mut Resource, c: f64, m: u32) {
        if let Resource::Guest { cpu, maxcpu, .. } = r {
            *cpu = Some(c);
            *maxcpu = Some(m);
        }
    }

    fn set_mem(r: &mut Resource, m: Option<u64>, host: Option<u64>, max: Option<u64>) {
        if let Resource::Guest {
            mem,
            memhost,
            maxmem,
            ..
        } = r
        {
            *mem = m;
            *memhost = host;
            *maxmem = max;
        }
    }

    fn vol(
        volid: &str,
        vmid: Option<u32>,
        content: &str,
        size: Option<u64>,
        used: Option<u64>,
    ) -> StorageVolume {
        StorageVolume {
            volid: volid.into(),
            vmid,
            content: content.into(),
            size,
            used,
        }
    }

    fn vmids(rows: &[WhoRow]) -> Vec<u32> {
        rows.iter()
            .filter_map(|r| match r.label {
                WhoLabel::Guest { vmid, .. } => Some(vmid),
                _ => None,
            })
            .collect()
    }

    const G: u64 = 1 << 30;

    #[test]
    fn cpu_who_ranks() {
        let res = vec![
            with(guest(100, "a", "running"), |r| set_cpu(r, 0.5, 2)), // 1.0 core
            with(guest(101, "a", "running"), |r| set_cpu(r, 0.25, 8)), // 2.0 cores
            with(guest(102, "a", "running"), |r| set_cpu(r, 0.5, 2)), // 1.0, ties 100
            with(guest(103, "b", "running"), |r| set_cpu(r, 1.0, 16)), // other node
        ];
        let rows = cpu_who("a", &res);
        assert_eq!(vmids(&rows), vec![101, 100, 102]);
        assert_eq!(rows[0].value, 2.0);
        assert_eq!(rows[0].of, Some(8.0));
    }

    #[test]
    fn memory_who_uses_memhost() {
        let res = vec![
            with(guest(100, "a", "running"), |r| {
                set_mem(r, Some(2 * G), Some(4 * G), Some(8 * G))
            }),
            with(guest(101, "a", "running"), |r| {
                set_mem(r, Some(3 * G), None, Some(4 * G))
            }),
        ];
        let rows = memory_who("a", &res);
        assert_eq!(vmids(&rows), vec![100, 101]);
        assert_eq!(rows[0].value, (4 * G) as f64);
        assert_eq!(rows[0].of, Some((8 * G) as f64));
        assert_eq!(rows[1].value, (3 * G) as f64);
    }

    #[test]
    fn stopped_not_in_memory_or_cpu() {
        let res = vec![with(guest(100, "a", "stopped"), |r| {
            set_cpu(r, 0.9, 4);
            set_mem(r, Some(G), None, Some(G));
        })];
        assert!(cpu_who("a", &res).is_empty());
        assert!(memory_who("a", &res).is_empty());
    }

    #[test]
    fn overcommit_counts_running_only() {
        let res = vec![
            with(guest(100, "a", "running"), |r| {
                set_mem(r, None, None, Some(8 * G))
            }),
            with(guest(101, "a", "running"), |r| {
                set_mem(r, None, None, Some(8 * G))
            }),
            with(guest(102, "a", "stopped"), |r| {
                set_mem(r, None, None, Some(64 * G))
            }),
            with(guest(103, "b", "running"), |r| {
                set_mem(r, None, None, Some(64 * G))
            }),
        ];
        assert_eq!(overcommit("a", &res, 12 * G), Some((16 * G, 12 * G)));
        assert_eq!(overcommit("a", &res, 16 * G), None);
        assert_eq!(overcommit("a", &res, 32 * G), None);
    }

    #[test]
    fn storage_who_groups() {
        let res = vec![
            guest(101, "a", "running"),
            guest(102, "a", "stopped"),
            guest(200, "b", "running"),
        ];
        let vols = vec![
            vol("p:vm-101-disk-0", Some(101), "images", Some(100 * G), None),
            vol(
                "p:subvol-102-disk-0",
                Some(102),
                "rootdir",
                Some(20 * G),
                Some(8 * G),
            ),
            vol(
                "p:backup/vzdump-101",
                Some(101),
                "backup",
                Some(5 * G),
                Some(5 * G),
            ),
            vol("p:iso/debian.iso", None, "iso", Some(G), Some(G)),
            vol(
                "p:vm-200-disk-0",
                Some(200),
                "images",
                Some(30 * G),
                Some(10 * G),
            ),
            vol("p:vm-999-disk-0", Some(999), "images", Some(G), Some(G)),
        ];
        let rows = storage_who("a", &vols, &res);
        let labels: Vec<_> = rows.iter().map(|r| r.label.clone()).collect();
        assert_eq!(
            labels,
            vec![
                WhoLabel::Guest {
                    vmid: 101,
                    name: "g101".into()
                },
                WhoLabel::Guest {
                    vmid: 102,
                    name: "g102".into()
                },
                WhoLabel::Backups,
                WhoLabel::Other,
                WhoLabel::OtherNodes,
            ]
        );
        assert_eq!(rows[0].value, (100 * G) as f64);
        assert!(rows[0].allocated);
        assert_eq!(rows[1].value, (8 * G) as f64);
        assert!(!rows[1].allocated);
        assert_eq!(rows[2].value, (5 * G) as f64);
        assert!(!rows[2].allocated);
        // iso (1G) plus the vmid that is not in resources (1G).
        assert_eq!(rows[3].value, (2 * G) as f64);
        assert_eq!(rows[4].value, (10 * G) as f64);
    }

    #[test]
    fn net_who_rate_and_reboot() {
        let res = vec![
            guest(100, "a", "running"),
            guest(101, "a", "running"),
            guest(102, "a", "running"),
        ];
        let t0 = Instant::now();
        let prev = NetSample {
            at: t0,
            counters: BTreeMap::from([(100, (1_000, 1_000)), (101, (9_000, 0)), (102, (0, 0))]),
        };
        let now = NetSample {
            at: t0 + Duration::from_secs(5),
            counters: BTreeMap::from([
                (100, (1_000 + 4_000_000, 1_000 + 1_000_000)), // 5 MB in 5 s
                (101, (100, 0)),                               // went down
                                                               // 102 missing
            ]),
        };
        let rows = net_who(&prev, &now, "a", &res);
        assert_eq!(vmids(&rows), vec![100]);
        assert_eq!(rows[0].value, 1_000_000.0);

        let same = NetSample {
            at: t0,
            counters: now.counters.clone(),
        };
        assert!(net_who(&prev, &same, "a", &res).is_empty());
    }

    #[test]
    fn top_five() {
        let rows: Vec<WhoRow> = (0..8)
            .map(|i| WhoRow {
                label: WhoLabel::Guest {
                    vmid: i,
                    name: i.to_string(),
                },
                value: f64::from(8 - i),
                of: None,
                allocated: false,
            })
            .collect();
        assert_eq!(top(&rows, false).len(), 5);
        assert_eq!(top(&rows, true).len(), 8);
        assert_eq!(top(&rows[..3], false).len(), 3);
    }

    #[test]
    fn nameless_guest_uses_vmid() {
        let res = vec![with(guest(7, "a", "running"), |r| {
            if let Resource::Guest { name, .. } = r {
                *name = None;
            }
            set_cpu(r, 0.1, 1);
        })];
        assert_eq!(
            cpu_who("a", &res)[0].label,
            WhoLabel::Guest {
                vmid: 7,
                name: "7".into()
            }
        );
    }
}
