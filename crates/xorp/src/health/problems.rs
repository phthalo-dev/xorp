//! What is wrong with a server, as plain data: a sorted problem list and the
//! page header's state. Pure: no GPUI, no I/O; time comes in as arguments.

use std::collections::{BTreeMap, HashMap, HashSet};

use proxmox_api::{ClusterNode, Disk, Quorum, Resource, TaskSummary, ZfsPool};

use crate::tree::RowKey;

/// A storage pool at this percentage or more is "nearly full".
pub const FULL_PCT: u64 = 90;
/// How long a failed task stays a problem, measured against its `endtime`.
pub const FAILED_WINDOW: i64 = 86_400;

/// What the page fetched for one node.
#[derive(Debug)]
pub struct NodeHealth {
    /// `None`: not readable (or not fetched).
    pub zfs: Option<Vec<ZfsPool>>,
    pub disks: Option<Vec<Disk>>,
    pub tasks: Vec<TaskSummary>,
}

pub struct HealthInput<'a> {
    pub server: &'a str,
    pub resources: &'a [Resource],
    pub status: &'a [ClusterNode],
    pub quorum: Option<&'a Quorum>,
    pub cluster_tasks: &'a [TaskSummary],
    /// Per node, what this page fetched (absent: not fetched yet).
    pub per_node: &'a BTreeMap<String, NodeHealth>,
}

/// The kinds, in the order they are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProblemKind {
    NodeOffline,
    Quorum,
    Zfs,
    Disk,
    Storage,
    Task,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    pub text: String,
    pub target: Option<RowKey>,
}

/// Every problem with the server, in display order: node offline, quorum,
/// ZFS, disk, storage (unavailable first, then fullest first), then failed
/// tasks newest first. The rest go by node and then by item name.
pub fn problems(input: &HealthInput, now: i64, local_hm: &dyn Fn(i64) -> String) -> Vec<Problem> {
    let mut out = offline_nodes(input);
    out.extend(quorum_problem(input));
    out.extend(zfs_problems(input));
    out.extend(disk_problems(input));
    out.extend(storage_problems(input));
    out.extend(task_problems(input, now, local_hm));
    out
}

fn node_key(input: &HealthInput, node: &str) -> RowKey {
    RowKey::Node {
        server: input.server.to_owned(),
        node: node.to_owned(),
    }
}

fn offline_nodes(input: &HealthInput) -> Vec<Problem> {
    let mut nodes: Vec<&str> = input
        .resources
        .iter()
        .filter_map(|r| match r {
            Resource::Node { node, status, .. } if status != "online" => Some(node.as_str()),
            _ => None,
        })
        .collect();
    nodes.sort_unstable();
    nodes
        .into_iter()
        .map(|node| Problem {
            kind: ProblemKind::NodeOffline,
            text: format!("{node} is offline"),
            target: Some(node_key(input, node)),
        })
        .collect()
}

/// Lost quorum, only for a cluster of more than one node.
fn quorum_problem(input: &HealthInput) -> Option<Problem> {
    input
        .quorum
        .filter(|q| q.nodes > 1 && !q.quorate)
        .map(|_| Problem {
            kind: ProblemKind::Quorum,
            text: "The cluster has lost quorum".to_owned(),
            target: None,
        })
}

fn zfs_problems(input: &HealthInput) -> Vec<Problem> {
    let mut found: Vec<(&str, &str, &str)> = Vec::new();
    for (node, health) in input.per_node {
        for pool in health.zfs.iter().flatten() {
            let h = pool.health.trim();
            if !h.is_empty() && !h.eq_ignore_ascii_case("ONLINE") {
                found.push((node, &pool.name, &pool.health));
            }
        }
    }
    found.sort_unstable_by_key(|(node, name, _)| (*node, *name));
    found
        .into_iter()
        .map(|(node, name, health)| Problem {
            kind: ProblemKind::Zfs,
            text: format!("{name} is {health} on {node}"),
            target: Some(node_key(input, node)),
        })
        .collect()
}

/// SMART health that is a problem: present, and not passed, OK, unknown or empty.
fn disk_unhealthy(disk: &Disk) -> Option<&str> {
    disk.health.as_deref().filter(|h| {
        let h = h.trim();
        !h.is_empty()
            && ["UNKNOWN", "PASSED", "OK"]
                .iter()
                .all(|healthy| !h.eq_ignore_ascii_case(healthy))
    })
}

fn disk_problems(input: &HealthInput) -> Vec<Problem> {
    let mut found: Vec<(&str, &Disk, &str)> = Vec::new();
    for (node, health) in input.per_node {
        for disk in health.disks.iter().flatten() {
            if let Some(h) = disk_unhealthy(disk) {
                found.push((node, disk, h));
            }
        }
    }
    found.sort_unstable_by_key(|(node, disk, _)| (*node, disk.devpath.as_str()));
    found
        .into_iter()
        .map(|(node, disk, health)| {
            let text = match &disk.model {
                Some(model) => {
                    format!("Disk {} ({model}) reports {health} on {node}", disk.devpath)
                }
                None => format!("Disk {} reports {health} on {node}", disk.devpath),
            };
            Problem {
                kind: ProblemKind::Disk,
                text,
                target: Some(node_key(input, node)),
            }
        })
        .collect()
}

/// `disk * 100 / maxdisk`, rounded down; `None` without a positive `maxdisk`.
pub(crate) fn used_pct(disk: Option<u64>, maxdisk: Option<u64>) -> Option<u64> {
    let (used, max) = (disk?, maxdisk.filter(|m| *m > 0)?);
    Some((u128::from(used) * 100 / u128::from(max)) as u64)
}

fn storage_problems(input: &HealthInput) -> Vec<Problem> {
    // (unavailable?, pct) per problem, with the node and storage names.
    struct Found<'a> {
        node: &'a str,
        storage: &'a str,
        pct: Option<u64>,
    }
    let offline: HashSet<&str> = input
        .resources
        .iter()
        .filter_map(|r| match r {
            Resource::Node { node, status, .. } if status != "online" => Some(node.as_str()),
            _ => None,
        })
        .collect();
    let mut found = Vec::new();
    for r in input.resources {
        let Resource::Storage {
            node,
            storage,
            disk,
            maxdisk,
            status,
            ..
        } = r
        else {
            continue;
        };
        if offline.contains(node.as_str()) {
            continue;
        }
        let unavailable = status.as_deref().is_some_and(|s| s != "available");
        if unavailable {
            found.push(Found {
                node,
                storage,
                pct: None,
            });
        } else if let Some(pct) = used_pct(*disk, *maxdisk).filter(|p| *p >= FULL_PCT) {
            found.push(Found {
                node,
                storage,
                pct: Some(pct),
            });
        }
    }
    // Unavailable (no pct) first, then the fullest; ties by node, storage.
    found.sort_by(|a, b| {
        let rank = |f: &Found| (f.pct.is_some(), std::cmp::Reverse(f.pct));
        rank(a)
            .cmp(&rank(b))
            .then_with(|| (a.node, a.storage).cmp(&(b.node, b.storage)))
    });
    found
        .into_iter()
        .map(|f| Problem {
            kind: ProblemKind::Storage,
            text: match f.pct {
                None => format!("{} is unavailable on {}", f.storage, f.node),
                Some(pct) => format!("{} is {pct}% full on {}", f.storage, f.node),
            },
            target: Some(RowKey::Storage {
                server: input.server.to_owned(),
                node: f.node.to_owned(),
                storage: f.storage.to_owned(),
            }),
        })
        .collect()
}

/// What a task group is keyed by: its type, and its id or else its node.
#[derive(Debug, PartialEq, Eq, Hash)]
struct TaskKey<'a> {
    kind: &'a str,
    id: Option<&'a str>,
    node: Option<&'a str>,
}

impl<'a> TaskKey<'a> {
    fn of(t: &'a TaskSummary) -> TaskKey<'a> {
        match t.id.as_deref() {
            Some(id) => TaskKey {
                kind: &t.kind,
                id: Some(id),
                node: None,
            },
            None => TaskKey {
                kind: &t.kind,
                id: None,
                node: Some(&t.node),
            },
        }
    }
}

fn is_failure(t: &TaskSummary) -> bool {
    t.endtime.is_some()
        && t.status
            .as_deref()
            .is_some_and(|s| s != "OK" && !s.starts_with("WARNINGS"))
}

fn task_problems(input: &HealthInput, now: i64, local_hm: &dyn Fn(i64) -> String) -> Vec<Problem> {
    let mut seen = HashSet::new();
    let tasks: Vec<&TaskSummary> = input
        .cluster_tasks
        .iter()
        .chain(input.per_node.values().flat_map(|n| &n.tasks))
        .filter(|t| seen.insert(t.upid.0.as_str()))
        .collect();

    // The latest successful end per group.
    let mut last_ok: HashMap<TaskKey, i64> = HashMap::new();
    for t in &tasks {
        if let (Some(end), Some(s)) = (t.endtime, t.status.as_deref())
            && (s == "OK" || s.starts_with("WARNINGS"))
        {
            let latest = last_ok.entry(TaskKey::of(t)).or_insert(end);
            *latest = (*latest).max(end);
        }
    }

    // The newest failure in the window, and how many, per group.
    let mut groups: HashMap<TaskKey, (&TaskSummary, i64, usize)> = HashMap::new();
    for t in &tasks {
        let Some(end) = t.endtime.filter(|_| is_failure(t)) else {
            continue;
        };
        if now - end > FAILED_WINDOW {
            continue;
        }
        let entry = groups.entry(TaskKey::of(t)).or_insert((t, end, 0));
        entry.2 += 1;
        if end > entry.1 {
            entry.0 = t;
            entry.1 = end;
        }
    }

    let mut found: Vec<(&TaskSummary, i64, usize)> = groups
        .into_iter()
        .filter(|(key, (_, end, _))| last_ok.get(key).is_none_or(|ok| ok <= end))
        .map(|(_, v)| v)
        .collect();
    // Newest first; ties by node, type and id for a stable order.
    found.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| (&a.0.node, &a.0.kind, &a.0.id).cmp(&(&b.0.node, &b.0.kind, &b.0.id)))
    });

    let guest_name = |vmid: u32| -> Option<String> {
        input.resources.iter().find_map(|r| match r {
            Resource::Guest { vmid: v, name, .. } if *v == vmid => name.clone(),
            _ => None,
        })
    };
    found
        .into_iter()
        .map(|(t, end, n)| {
            let description = task_description(&t.kind, t.id.as_deref(), &t.node, &guest_name);
            let mut text = format!("{description} failed ({})", local_hm(end));
            if n > 1 {
                text.push_str(&format!(" (×{n})"));
            }
            let vmid =
                t.id.as_deref()
                    .filter(|_| names_guest(&t.kind))
                    .and_then(|id| id.parse::<u32>().ok());
            let target = match vmid {
                Some(vmid) => RowKey::Guest {
                    server: input.server.to_owned(),
                    vmid,
                },
                None => node_key(input, &t.node),
            };
            Problem {
                kind: ProblemKind::Task,
                text,
                target: Some(target),
            }
        })
        .collect()
}

/// The verb phrase for task types that act on a guest.
fn guest_verb(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "vzdump" => "Backup of",
        "qmstart" | "vzstart" => "Start of",
        "qmshutdown" | "vzshutdown" => "Shutdown of",
        "qmstop" | "vzstop" => "Stop of",
        "qmreboot" | "vzreboot" => "Reboot of",
        "qmsnapshot" | "vzsnapshot" => "Snapshot of",
        "qmrollback" | "vzrollback" => "Rollback of",
        "qmigrate" | "vzmigrate" => "Migration of",
        _ => return None,
    })
}

/// Whether a task of this type has a guest for its id.
pub fn names_guest(kind: &str) -> bool {
    guest_verb(kind).is_some()
}

/// A task in words: `Backup of web01`, `Backup job on pve1`, and for types
/// without a phrase, `{type} on {node}`. A guest is its name, else its VMID.
pub fn task_description(
    kind: &str,
    id: Option<&str>,
    node: &str,
    guest_name: &dyn Fn(u32) -> Option<String>,
) -> String {
    match (guest_verb(kind), id) {
        (Some(verb), Some(id)) => {
            let name = id.parse::<u32>().ok().and_then(guest_name);
            format!("{verb} {}", name.as_deref().unwrap_or(id))
        }
        (Some(_), None) if kind == "vzdump" => format!("Backup job on {node}"),
        _ => format!("{kind} on {node}"),
    }
}

/// The page header's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderState {
    Checking,
    Healthy,
    Problems(usize),
    /// The server can't be reached; `message` goes underneath.
    Unreachable {
        message: String,
    },
}

pub fn header_text(state: &HeaderState, label: &str) -> String {
    match state {
        HeaderState::Checking => "Checking…".to_owned(),
        HeaderState::Healthy => "● Healthy".to_owned(),
        HeaderState::Problems(1) => "▲ 1 problem".to_owned(),
        HeaderState::Problems(n) => format!("▲ {n} problems"),
        HeaderState::Unreachable { .. } => format!("▲ Can't reach {label}"),
    }
}

/// `12d`, `5h` or `42m`: the largest unit that fits.
pub fn uptime_text(secs: u64) -> String {
    match secs {
        s if s >= 86_400 => format!("{}d", s / 86_400),
        s if s >= 3_600 => format!("{}h", s / 3_600),
        s => format!("{}m", s / 60),
    }
}

/// `Quorum: {online} of {total} nodes online`; none for a standalone host
/// (no cluster entry) or a one-node cluster.
pub fn quorum_line(status: &[ClusterNode], quorum: Option<&Quorum>) -> Option<String> {
    let total = quorum.map(|q| q.nodes).filter(|n| *n > 1)?;
    let online = status.iter().filter(|n| n.online).count();
    Some(format!("Quorum: {online} of {total} nodes online"))
}

#[cfg(test)]
mod tests {
    use proxmox_api::Upid;

    use super::*;

    const NOW: i64 = 1_700_000_000;

    fn hm(t: i64) -> String {
        // A fixed "local" zone: minutes and hours of the epoch second.
        format!("{:02}:{:02}", t / 3600 % 24, t / 60 % 60)
    }

    fn node(name: &str, status: &str) -> Resource {
        Resource::Node {
            node: name.into(),
            status: status.into(),
            cpu: None,
            maxcpu: None,
            mem: None,
            maxmem: None,
            uptime: None,
        }
    }

    fn storage(node: &str, name: &str, disk: u64, maxdisk: u64, status: &str) -> Resource {
        Resource::Storage {
            node: node.into(),
            storage: name.into(),
            plugintype: None,
            disk: Some(disk),
            maxdisk: Some(maxdisk),
            status: Some(status.into()),
        }
    }

    fn guest(vmid: u32, name: &str) -> Resource {
        Resource::Guest {
            kind: proxmox_api::GuestKind::Qemu,
            vmid,
            node: "pve1".into(),
            name: Some(name.into()),
            status: "running".into(),
            template: false,
            cpu: None,
            maxcpu: None,
            mem: None,
            maxmem: None,
            memhost: None,
            disk: None,
            maxdisk: None,
            netin: None,
            netout: None,
        }
    }

    fn task(
        node: &str,
        start: i64,
        kind: &str,
        id: &str,
        end: Option<i64>,
        status: Option<&str>,
    ) -> TaskSummary {
        TaskSummary {
            upid: Upid(format!(
                "UPID:{node}:00001234:00005678:{start:08X}:{kind}:{id}:root@pam!xorp:"
            )),
            node: node.into(),
            kind: kind.into(),
            id: (!id.is_empty()).then(|| id.to_owned()),
            user: "root@pam".into(),
            starttime: start,
            endtime: end,
            status: status.map(Into::into),
        }
    }

    fn failed(node: &str, kind: &str, id: &str, end: i64) -> TaskSummary {
        task(node, end - 5, kind, id, Some(end), Some("job errors"))
    }

    fn run(
        resources: &[Resource],
        quorum: Option<Quorum>,
        cluster_tasks: &[TaskSummary],
        per_node: &BTreeMap<String, NodeHealth>,
    ) -> Vec<Problem> {
        problems(
            &HealthInput {
                server: "s1",
                resources,
                status: &[],
                quorum: quorum.as_ref(),
                cluster_tasks,
                per_node,
            },
            NOW,
            &hm,
        )
    }

    fn texts(p: &[Problem]) -> Vec<&str> {
        p.iter().map(|p| p.text.as_str()).collect()
    }

    fn node_key(n: &str) -> Option<RowKey> {
        Some(RowKey::Node {
            server: "s1".into(),
            node: n.into(),
        })
    }

    fn health(
        zfs: Option<Vec<ZfsPool>>,
        disks: Option<Vec<Disk>>,
        tasks: Vec<TaskSummary>,
    ) -> NodeHealth {
        NodeHealth { zfs, disks, tasks }
    }

    fn per(node: &str, h: NodeHealth) -> BTreeMap<String, NodeHealth> {
        BTreeMap::from([(node.to_owned(), h)])
    }

    #[test]
    fn healthy_when_nothing_wrong() {
        let res = [
            node("pve1", "online"),
            storage("pve1", "local", 50, 100, "available"),
        ];
        assert!(run(&res, None, &[], &BTreeMap::new()).is_empty());
    }

    #[test]
    fn offline_node() {
        let res = [node("pve1", "online"), node("pve2", "offline")];
        let p = run(&res, None, &[], &BTreeMap::new());
        assert_eq!(texts(&p), ["pve2 is offline"]);
        assert_eq!(p[0].target, node_key("pve2"));
    }

    #[test]
    fn lost_quorum() {
        let q = Quorum {
            nodes: 3,
            quorate: false,
        };
        let p = run(&[], Some(q), &[], &BTreeMap::new());
        assert_eq!(texts(&p), ["The cluster has lost quorum"]);
        assert_eq!(p[0].target, None);
        let ok = Quorum {
            nodes: 3,
            quorate: true,
        };
        assert!(run(&[], Some(ok), &[], &BTreeMap::new()).is_empty());
    }

    #[test]
    fn single_node_cluster_has_no_quorum_problem() {
        let q = Quorum {
            nodes: 1,
            quorate: false,
        };
        assert!(run(&[], Some(q), &[], &BTreeMap::new()).is_empty());
        let q = Quorum {
            nodes: 0,
            quorate: false,
        };
        assert!(run(&[], Some(q), &[], &BTreeMap::new()).is_empty());
        let q = Quorum {
            nodes: 2,
            quorate: false,
        };
        assert_eq!(run(&[], Some(q), &[], &BTreeMap::new()).len(), 1);
    }

    #[test]
    fn standalone_has_no_quorum_problem() {
        assert!(run(&[], None, &[], &BTreeMap::new()).is_empty());
    }

    #[test]
    fn storage_full_and_unavailable() {
        let res = [
            storage("pve1", "local-zfs", 93, 100, "available"),
            storage("pve1", "edge", 89, 100, "available"),
            storage("pve1", "nfs", 0, 100, "unknown"),
            Resource::Storage {
                node: "pve1".into(),
                storage: "empty".into(),
                plugintype: None,
                disk: Some(5),
                maxdisk: Some(0),
                status: Some("available".into()),
            },
        ];
        let p = run(&res, None, &[], &BTreeMap::new());
        assert_eq!(
            texts(&p),
            [
                "nfs is unavailable on pve1",
                "local-zfs is 93% full on pve1"
            ]
        );
        assert_eq!(
            p[1].target,
            Some(RowKey::Storage {
                server: "s1".into(),
                node: "pve1".into(),
                storage: "local-zfs".into()
            })
        );
    }

    #[test]
    fn storage_pct_rounds_down() {
        // 899/1000 is 89.9%: not full. 905/1000 is 90.5%: "90".
        let res = [
            storage("pve1", "a", 899, 1000, "available"),
            storage("pve1", "b", 905, 1000, "available"),
        ];
        assert_eq!(
            texts(&run(&res, None, &[], &BTreeMap::new())),
            ["b is 90% full on pve1"]
        );
    }

    #[test]
    fn storage_order_unavailable_then_fullest_then_node_then_name() {
        let res = [
            storage("pve2", "b", 95, 100, "available"),
            storage("pve1", "b", 95, 100, "available"),
            storage("pve1", "a", 95, 100, "available"),
            storage("pve1", "z", 99, 100, "available"),
            storage("pve2", "u", 0, 100, "unknown"),
            storage("pve1", "u", 0, 100, "unknown"),
        ];
        assert_eq!(
            texts(&run(&res, None, &[], &BTreeMap::new())),
            [
                "u is unavailable on pve1",
                "u is unavailable on pve2",
                "z is 99% full on pve1",
                "a is 95% full on pve1",
                "b is 95% full on pve1",
                "b is 95% full on pve2",
            ]
        );
    }

    #[test]
    fn zfs_and_disk() {
        let disk = |dev: &str, model: Option<&str>, h: Option<&str>| Disk {
            devpath: dev.into(),
            model: model.map(Into::into),
            health: h.map(Into::into),
        };
        let pools = vec![
            ZfsPool {
                name: "rpool".into(),
                health: "ONLINE".into(),
            },
            ZfsPool {
                name: "tank".into(),
                health: "DEGRADED".into(),
            },
        ];
        let disks = vec![
            disk("/dev/sda", Some("X"), Some("FAILED")),
            disk("/dev/sdb", None, Some("FAILED")),
            disk("/dev/sdc", None, Some("UNKNOWN")),
            disk("/dev/sdd", None, Some("")),
            disk("/dev/sde", None, None),
            disk("/dev/sdf", None, Some("PASSED")),
        ];
        let p = run(
            &[],
            None,
            &[],
            &per("pve1", health(Some(pools), Some(disks), vec![])),
        );
        assert_eq!(
            texts(&p),
            [
                "tank is DEGRADED on pve1",
                "Disk /dev/sda (X) reports FAILED on pve1",
                "Disk /dev/sdb reports FAILED on pve1",
            ]
        );
        assert!(p.iter().all(|p| p.target == node_key("pve1")));
    }

    #[test]
    fn unreadable_zfs_and_disks_are_not_problems() {
        let p = run(&[], None, &[], &per("pve1", health(None, None, vec![])));
        assert!(p.is_empty());
    }

    #[test]
    fn failed_task_copy_and_target() {
        let end = 10 * 3600;
        let res = [guest(101, "web01")];
        let tasks = [
            failed("pve1", "vzdump", "101", end),
            failed("pve1", "vzdump", "", end - 100),
            failed("pve1", "aptupdate", "", end - 200),
        ];
        let p = problems(
            &HealthInput {
                server: "s1",
                resources: &res,
                status: &[],
                quorum: None,
                cluster_tasks: &tasks,
                per_node: &BTreeMap::new(),
            },
            end + 60,
            &hm,
        );
        assert_eq!(
            texts(&p),
            [
                "Backup of web01 failed (10:00)",
                "Backup job on pve1 failed (09:58)",
                "aptupdate on pve1 failed (09:56)",
            ]
        );
        assert_eq!(
            p[0].target,
            Some(RowKey::Guest {
                server: "s1".into(),
                vmid: 101
            })
        );
        assert_eq!(p[1].target, node_key("pve1"));
        assert_eq!(p[2].target, node_key("pve1"));
    }

    #[test]
    fn guest_without_a_name_falls_back_to_its_vmid() {
        let tasks = [failed("pve1", "qmstart", "205", NOW - 10)];
        let p = run(&[], None, &tasks, &BTreeMap::new());
        assert!(
            p[0].text.starts_with("Start of 205 failed ("),
            "{}",
            p[0].text
        );
    }

    #[test]
    fn warnings_and_running_are_not_failures() {
        let tasks = [
            task(
                "pve1",
                1,
                "vzdump",
                "101",
                Some(NOW - 10),
                Some("WARNINGS: 1"),
            ),
            task("pve1", 2, "vzdump", "102", None, Some("job errors")),
            task("pve1", 3, "vzdump", "103", None, None),
            task(
                "pve1",
                4,
                "vzdump",
                "104",
                Some(NOW - 25 * 3600),
                Some("job errors"),
            ),
            task("pve1", 5, "vzdump", "105", Some(NOW - 10), None),
        ];
        assert!(run(&[], None, &tasks, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn window_edge_is_inclusive() {
        let tasks = [
            failed("pve1", "vzdump", "101", NOW - FAILED_WINDOW),
            failed("pve1", "vzdump", "102", NOW - FAILED_WINDOW - 1),
        ];
        let p = run(&[], None, &tasks, &BTreeMap::new());
        assert_eq!(p.len(), 1);
        assert!(p[0].text.starts_with("Backup of 101"));
    }

    #[test]
    fn repeats_collapse() {
        let tasks = [
            failed("pve1", "vzdump", "101", NOW - 300),
            failed("pve1", "vzdump", "101", NOW - 100),
            failed("pve1", "vzdump", "101", NOW - 200),
        ];
        let p = run(&[], None, &tasks, &BTreeMap::new());
        assert_eq!(p.len(), 1);
        assert_eq!(
            p[0].text,
            format!("Backup of 101 failed ({}) (×3)", hm(NOW - 100))
        );
    }

    #[test]
    fn id_less_repeats_group_by_node() {
        let tasks = [
            failed("pve1", "aptupdate", "", NOW - 100),
            failed("pve2", "aptupdate", "", NOW - 200),
            failed("pve1", "aptupdate", "", NOW - 300),
        ];
        let p = run(&[], None, &tasks, &BTreeMap::new());
        assert_eq!(p.len(), 2);
        assert!(p[0].text.starts_with("aptupdate on pve1") && p[0].text.ends_with("(×2)"));
        assert!(p[1].text.starts_with("aptupdate on pve2") && !p[1].text.contains('×'));
    }

    #[test]
    fn later_success_clears() {
        let t = NOW - 1000;
        let tasks = [
            failed("pve1", "vzdump", "101", t),
            task("pve1", t + 50, "vzdump", "101", Some(t + 60), Some("OK")),
        ];
        assert!(run(&[], None, &tasks, &BTreeMap::new()).is_empty());
        // A success before the failure doesn't clear it.
        let tasks = [
            task("pve1", t - 100, "vzdump", "101", Some(t - 90), Some("OK")),
            failed("pve1", "vzdump", "101", t),
        ];
        assert_eq!(run(&[], None, &tasks, &BTreeMap::new()).len(), 1);
        // A success for another guest doesn't clear it either.
        let tasks = [
            failed("pve1", "vzdump", "101", t),
            task("pve1", t + 50, "vzdump", "102", Some(t + 60), Some("OK")),
        ];
        assert_eq!(run(&[], None, &tasks, &BTreeMap::new()).len(), 1);
    }

    /// A failure still in `/cluster/tasks`, retried successfully later: the
    /// OK run is only in the node's own task list (fetched by the page), and
    /// still clears it.
    #[test]
    fn later_success_in_node_tasks_clears_cluster_failure() {
        let t = NOW - 1000;
        let cluster = [failed("pve1", "vzdump", "101", t)];
        let ok = task("pve1", t + 50, "vzdump", "101", Some(t + 60), Some("OK"));
        let per_node = per("pve1", health(None, None, vec![ok]));
        assert!(run(&[], None, &cluster, &per_node).is_empty());
    }

    #[test]
    fn per_node_and_cluster_tasks_dedupe() {
        let t = failed("pve1", "vzdump", "101", NOW - 100);
        let other = per("pve1", health(None, None, vec![t.clone()]));
        let p = run(&[], None, std::slice::from_ref(&t), &other);
        assert_eq!(p.len(), 1);
        assert!(!p[0].text.contains('×'));
    }

    #[test]
    fn per_node_tasks_count_alone() {
        let t = failed("pve1", "vzdump", "101", NOW - 100);
        let p = run(&[], None, &[], &per("pve1", health(None, None, vec![t])));
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn tasks_newest_first() {
        let tasks = [
            failed("pve1", "vzdump", "101", NOW - 300),
            failed("pve1", "vzdump", "102", NOW - 100),
        ];
        let p = run(&[], None, &tasks, &BTreeMap::new());
        assert!(p[0].text.starts_with("Backup of 102"));
        assert!(p[1].text.starts_with("Backup of 101"));
    }

    #[test]
    fn order() {
        let res = [
            storage("pve1", "nfs", 0, 100, "unknown"),
            node("pve2", "offline"),
        ];
        let per = per(
            "pve1",
            health(
                Some(vec![ZfsPool {
                    name: "tank".into(),
                    health: "FAULTED".into(),
                }]),
                Some(vec![Disk {
                    devpath: "/dev/sda".into(),
                    model: None,
                    health: Some("FAILED".into()),
                }]),
                vec![failed("pve1", "aptupdate", "", NOW - 5)],
            ),
        );
        let q = Quorum {
            nodes: 3,
            quorate: false,
        };
        let kinds: Vec<_> = run(&res, Some(q), &[], &per)
            .iter()
            .map(|p| p.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                ProblemKind::NodeOffline,
                ProblemKind::Quorum,
                ProblemKind::Zfs,
                ProblemKind::Disk,
                ProblemKind::Storage,
                ProblemKind::Task,
            ]
        );
    }

    #[test]
    fn task_descriptions() {
        let name = |v: u32| (v == 7).then(|| "web".to_owned());
        let d = |kind, id| task_description(kind, id, "pve1", &name);
        assert_eq!(d("vzdump", Some("7")), "Backup of web");
        assert_eq!(d("vzdump", None), "Backup job on pve1");
        assert_eq!(d("qmstart", Some("7")), "Start of web");
        assert_eq!(d("vzstart", Some("8")), "Start of 8");
        assert_eq!(d("qmshutdown", Some("7")), "Shutdown of web");
        assert_eq!(d("vzstop", Some("7")), "Stop of web");
        assert_eq!(d("qmreboot", Some("7")), "Reboot of web");
        assert_eq!(d("qmsnapshot", Some("7")), "Snapshot of web");
        assert_eq!(d("vzrollback", Some("7")), "Rollback of web");
        assert_eq!(d("qmigrate", Some("7")), "Migration of web");
        assert_eq!(d("aptupdate", None), "aptupdate on pve1");
        assert_eq!(d("srvreload", Some("x")), "srvreload on pve1");
        assert!(names_guest("vzdump") && names_guest("qmigrate"));
        assert!(!names_guest("aptupdate"));
    }

    #[test]
    fn offline_node_hides_its_storage_problems() {
        let res = [
            node("pve2", "offline"),
            storage("pve2", "nfs", 0, 100, "unknown"),
            storage("pve2", "full", 95, 100, "available"),
        ];
        let p = run(&res, None, &[], &BTreeMap::new());
        assert_eq!(texts(&p), ["pve2 is offline"]);
    }

    #[test]
    fn unavailable_full_pool_is_only_unavailable() {
        let res = [storage("pve1", "nfs", 95, 100, "unknown")];
        let p = run(&res, None, &[], &BTreeMap::new());
        assert_eq!(texts(&p), ["nfs is unavailable on pve1"]);
    }

    #[test]
    fn ok_disk_and_blank_zfs_health_are_not_problems() {
        let disk = |h: &str| Disk {
            devpath: "/dev/sda".into(),
            model: None,
            health: Some(h.into()),
        };
        let pool = |h: &str| ZfsPool {
            name: "tank".into(),
            health: h.into(),
        };
        let h = health(
            Some(vec![pool(""), pool("  ")]),
            Some(vec![disk("OK"), disk("ok")]),
            vec![],
        );
        assert!(run(&[], None, &[], &per("pve1", h)).is_empty());
    }

    #[test]
    fn later_warnings_run_clears() {
        let t = NOW - 1000;
        let tasks = [
            failed("pve1", "vzdump", "101", t),
            task(
                "pve1",
                t + 50,
                "vzdump",
                "101",
                Some(t + 60),
                Some("WARNINGS: 1"),
            ),
        ];
        assert!(run(&[], None, &tasks, &BTreeMap::new()).is_empty());
    }

    #[test]
    fn header_texts() {
        let t = |s: HeaderState| header_text(&s, "Lab");
        assert_eq!(t(HeaderState::Checking), "Checking…");
        assert_eq!(t(HeaderState::Healthy), "● Healthy");
        assert_eq!(t(HeaderState::Problems(1)), "▲ 1 problem");
        assert_eq!(t(HeaderState::Problems(2)), "▲ 2 problems");
        assert_eq!(
            t(HeaderState::Unreachable {
                message: "boom".into()
            }),
            "▲ Can't reach Lab"
        );
    }

    #[test]
    fn uptime_texts() {
        assert_eq!(uptime_text(1_036_800), "12d");
        assert_eq!(uptime_text(18_000), "5h");
        assert_eq!(uptime_text(2_520), "42m");
        assert_eq!(uptime_text(0), "0m");
        assert_eq!(uptime_text(86_399), "23h");
        assert_eq!(uptime_text(3_599), "59m");
    }

    #[test]
    fn quorum_line_text() {
        let n = |name: &str, online| ClusterNode {
            name: name.into(),
            ip: None,
            local: false,
            online,
        };
        let status = [n("a", true), n("b", true), n("c", false)];
        let q = |nodes| Quorum {
            nodes,
            quorate: true,
        };
        assert_eq!(
            quorum_line(&status, Some(&q(3))).as_deref(),
            Some("Quorum: 2 of 3 nodes online")
        );
        assert_eq!(quorum_line(&status, Some(&q(1))), None);
        assert_eq!(quorum_line(&status, None), None);
    }
}
