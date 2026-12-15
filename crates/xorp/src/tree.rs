//! The sidebar's resource tree as plain data: servers → nodes → guests (by
//! VMID), then each node's storage branch. [`flatten`] turns the servers'
//! last data, the expanded keys and the filter into the visible rows; the
//! view only draws them. No GPUI here.

use std::collections::{BTreeMap, HashSet};

use proxmox_api::{GuestKind, Resource};

/// A row's stable identity across refreshes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RowKey {
    Server(String),
    Node {
        server: String,
        node: String,
    },
    Guest {
        server: String,
        vmid: u32,
    },
    StorageGroup {
        server: String,
        node: String,
    },
    Storage {
        server: String,
        node: String,
        storage: String,
    },
}

impl RowKey {
    pub fn server(&self) -> &str {
        match self {
            RowKey::Server(server)
            | RowKey::Node { server, .. }
            | RowKey::Guest { server, .. }
            | RowKey::StorageGroup { server, .. }
            | RowKey::Storage { server, .. } => server,
        }
    }
}

/// The dot drawn before a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    Online,
    Offline,
    Running,
    Stopped,
    Paused,
    Other,
    /// A power action is in flight for this guest.
    Pending,
    None,
}

/// What a row stands for, for its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Server,
    Node,
    Vm,
    Container,
    StorageGroup,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub key: RowKey,
    pub kind: RowKind,
    pub depth: u8,
    pub label: String,
    /// Muted secondary text: figures, a template mark, a server's state.
    pub detail: String,
    pub status: RowStatus,
    pub expandable: bool,
    pub expanded: bool,
    pub dimmed: bool,
    /// A guest with an SSH session open: the row shows a terminal glyph.
    pub session: bool,
}

/// One server as the tree needs it.
pub struct TreeServer<'a> {
    pub id: &'a str,
    pub label: &'a str,
    /// The last `/cluster/resources` answer, kept through failures.
    pub resources: &'a [Resource],
    /// The client is being built.
    pub connecting: bool,
    /// Some poll is failing: the data may be out of date.
    pub stale: bool,
    /// The certificate was refused: the server shows `error` over its last
    /// rows, dimmed.
    pub cert_problem: bool,
    /// The error shown for the server, if any.
    pub error: Option<String>,
    /// The last successful poll, as local `hh:mm`.
    pub last_update: Option<String>,
    /// VMIDs with a power action in flight (`ServerState.pending`).
    pub pending: &'a HashSet<u32>,
    /// VMIDs with an SSH session open (the workspace's guest sessions).
    pub sessions: &'a HashSet<u32>,
}

pub const CONNECTING_TEXT: &str = "Connecting…";
pub const STORAGE_LABEL: &str = "Storage";

/// The stale suffix on a server row (the UI copy table).
pub fn stale_text(last_update: &str) -> String {
    format!("offline · last update {last_update}")
}

/// The visible rows. Servers in the order given; under a server its nodes
/// by name; under a node its guests by VMID, then its storage branch.
/// Collapsed rows hide their children, except while filtering: then the
/// rows whose name (or VMID) contains `filter` show, with their ancestors.
pub fn flatten(servers: &[TreeServer<'_>], expanded: &HashSet<RowKey>, filter: &str) -> Vec<Row> {
    let query = filter.trim().to_lowercase();
    let shown = Shown {
        expanded,
        query: &query,
    };
    let mut rows = Vec::new();
    for server in servers {
        shown.emit(&server_tree(server), &mut rows);
    }
    rows
}

/// A row and its children, before collapsing and filtering.
struct Item {
    row: Row,
    /// What the filter matches: the name, and a guest's VMID.
    text: String,
    children: Vec<Item>,
}

struct Shown<'a> {
    expanded: &'a HashSet<RowKey>,
    query: &'a str,
}

impl Shown<'_> {
    /// Emits `item` and what shows under it; whether it showed.
    fn emit(&self, item: &Item, out: &mut Vec<Row>) -> bool {
        let mut row = item.row.clone();
        row.expandable = !item.children.is_empty();
        if self.query.is_empty() {
            row.expanded = row.expandable && self.expanded.contains(&row.key);
            out.push(row);
            if out.last().is_some_and(|r| r.expanded) {
                for child in &item.children {
                    self.emit(child, out);
                }
            }
            return true;
        }
        let at = out.len();
        out.push(row);
        let mut any = false;
        for child in &item.children {
            any |= self.emit(child, out);
        }
        if !any && !item.text.to_lowercase().contains(self.query) {
            out.truncate(at);
            return false;
        }
        out[at].expanded = any;
        true
    }
}

fn server_tree(server: &TreeServer<'_>) -> Item {
    let id = server.id.to_owned();
    let (status, detail) = if server.cert_problem {
        (RowStatus::Offline, server.error.clone().unwrap_or_default())
    } else if server.connecting {
        (RowStatus::None, CONNECTING_TEXT.to_owned())
    } else if server.stale {
        let detail = match (&server.last_update, &server.error) {
            (Some(at), _) => stale_text(at),
            (None, Some(e)) => e.clone(),
            (None, None) => "offline".to_owned(),
        };
        (RowStatus::Offline, detail)
    } else if let Some(e) = &server.error {
        (RowStatus::Offline, e.clone())
    } else {
        (RowStatus::Online, String::new())
    };
    // A refused certificate keeps the last rows (fetched over a trusted
    // connection), dimmed: node shells don't need the API.
    let dimmed = server.stale || server.cert_problem;
    let children = node_items(server, dimmed);
    Item {
        row: row(
            RowKey::Server(id),
            RowKind::Server,
            0,
            server.label,
            detail,
            status,
            dimmed,
        ),
        text: server.label.to_owned(),
        children,
    }
}

fn row(
    key: RowKey,
    kind: RowKind,
    depth: u8,
    label: &str,
    detail: String,
    status: RowStatus,
    dimmed: bool,
) -> Row {
    Row {
        key,
        kind,
        depth,
        label: label.to_owned(),
        detail,
        status,
        expandable: false,
        expanded: false,
        dimmed,
        session: false,
    }
}

#[derive(Default)]
struct NodeParts<'a> {
    node: Option<&'a Resource>,
    guests: Vec<&'a Resource>,
    storage: Vec<&'a Resource>,
}

fn node_items(server: &TreeServer<'_>, dimmed: bool) -> Vec<Item> {
    let mut nodes: BTreeMap<&str, NodeParts<'_>> = BTreeMap::new();
    for r in server.resources {
        match r {
            Resource::Node { node, .. } => nodes.entry(node).or_default().node = Some(r),
            Resource::Guest { node, .. } => nodes.entry(node).or_default().guests.push(r),
            Resource::Storage { node, .. } => nodes.entry(node).or_default().storage.push(r),
            Resource::Other => {}
        }
    }
    let sid = server.id;
    nodes
        .into_iter()
        .map(|(name, mut parts)| {
            parts.guests.sort_by_key(|g| match g {
                Resource::Guest { vmid, .. } => *vmid,
                _ => 0,
            });
            parts
                .storage
                .sort_by(|a, b| storage_name(a).cmp(storage_name(b)));
            let mut children: Vec<Item> = parts
                .guests
                .iter()
                .filter_map(|g| guest_item(sid, g, server, dimmed))
                .collect();
            let storage: Vec<Item> = parts
                .storage
                .iter()
                .filter_map(|s| storage_item(sid, s, dimmed))
                .collect();
            if !storage.is_empty() {
                let key = RowKey::StorageGroup {
                    server: sid.to_owned(),
                    node: name.to_owned(),
                };
                children.push(Item {
                    row: row(
                        key,
                        RowKind::StorageGroup,
                        2,
                        STORAGE_LABEL,
                        String::new(),
                        RowStatus::None,
                        dimmed,
                    ),
                    // Only its entries match.
                    text: String::new(),
                    children: storage,
                });
            }
            let (status, detail) = match parts.node {
                Some(Resource::Node {
                    status,
                    cpu,
                    mem,
                    maxmem,
                    ..
                }) => (
                    if status == "online" {
                        RowStatus::Online
                    } else {
                        RowStatus::Offline
                    },
                    node_detail(*cpu, *mem, *maxmem),
                ),
                _ => (RowStatus::None, String::new()),
            };
            let key = RowKey::Node {
                server: sid.to_owned(),
                node: name.to_owned(),
            };
            Item {
                row: row(key, RowKind::Node, 1, name, detail, status, dimmed),
                text: name.to_owned(),
                children,
            }
        })
        .collect()
}

fn storage_name(r: &Resource) -> &str {
    match r {
        Resource::Storage { storage, .. } => storage,
        _ => "",
    }
}

const GIB: f64 = (1u64 << 30) as f64;

/// `{cpu%} · {used}/{total} GiB`; empty when the node sends no figures
/// (it is offline).
fn node_detail(cpu: Option<f64>, mem: Option<u64>, maxmem: Option<u64>) -> String {
    match (cpu, mem, maxmem) {
        (Some(cpu), Some(mem), Some(maxmem)) => format!(
            "{:.0}% · {:.1}/{:.1} GiB",
            cpu * 100.,
            mem as f64 / GIB,
            maxmem as f64 / GIB
        ),
        _ => String::new(),
    }
}

/// A guest's row label: `{vmid} {name}`, or the VMID alone.
pub fn guest_label(vmid: u32, name: Option<&str>) -> String {
    match name {
        Some(name) if !name.is_empty() => format!("{vmid} {name}"),
        _ => vmid.to_string(),
    }
}

fn guest_item(server: &str, r: &Resource, tree: &TreeServer<'_>, dimmed: bool) -> Option<Item> {
    let Resource::Guest {
        kind,
        vmid,
        name,
        status,
        template,
        ..
    } = r
    else {
        return None;
    };
    let label = guest_label(*vmid, name.as_deref());
    let status = if tree.pending.contains(vmid) {
        RowStatus::Pending
    } else {
        match status.as_str() {
            "running" => RowStatus::Running,
            "stopped" => RowStatus::Stopped,
            "paused" => RowStatus::Paused,
            _ => RowStatus::Other,
        }
    };
    let kind = match kind {
        GuestKind::Qemu => RowKind::Vm,
        GuestKind::Lxc => RowKind::Container,
    };
    let detail = if *template {
        "template".to_owned()
    } else {
        String::new()
    };
    let key = RowKey::Guest {
        server: server.to_owned(),
        vmid: *vmid,
    };
    let mut row = row(key, kind, 2, &label, detail, status, dimmed || *template);
    row.session = tree.sessions.contains(vmid);
    Some(Item {
        row,
        text: label,
        children: Vec::new(),
    })
}

fn storage_item(server: &str, r: &Resource, dimmed: bool) -> Option<Item> {
    let Resource::Storage {
        node,
        storage,
        plugintype,
        disk,
        maxdisk,
        status,
    } = r
    else {
        return None;
    };
    let kind = plugintype.as_deref().unwrap_or("storage");
    let detail = match (disk, maxdisk) {
        (Some(used), Some(total)) if *total > 0 => {
            format!("{kind} · {:.0}%", *used as f64 * 100. / *total as f64)
        }
        _ => kind.to_owned(),
    };
    let status = match status.as_deref() {
        Some("available") => RowStatus::Online,
        Some(_) => RowStatus::Offline,
        None => RowStatus::None,
    };
    let key = RowKey::Storage {
        server: server.to_owned(),
        node: node.clone(),
        storage: storage.clone(),
    };
    Some(Item {
        row: row(key, RowKind::Storage, 3, storage, detail, status, dimmed),
        text: storage.clone(),
        children: Vec::new(),
    })
}

/// The index of `old` in `rows` after a refresh; if it is gone, the nearest
/// row that survived: a neighbouring guest, else its node or storage
/// branch, else its server, else (its server gone too) the row now where it
/// was, `old_index`, clamped to the last row.
pub fn keep_selection(
    old: Option<&RowKey>,
    old_index: Option<usize>,
    rows: &[Row],
) -> Option<usize> {
    let old = old?;
    if rows.is_empty() {
        return None;
    }
    let find = |key: &RowKey| rows.iter().position(|r| r.key == *key);
    if let Some(i) = find(old) {
        return Some(i);
    }
    let server = old.server();
    let fallback = match old {
        RowKey::Guest { vmid, .. } => rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match &r.key {
                RowKey::Guest { server: s, vmid: v } if s == server => Some((v.abs_diff(*vmid), i)),
                _ => None,
            })
            .min()
            .map(|(_, i)| i),
        RowKey::Storage { node, .. } => find(&RowKey::StorageGroup {
            server: server.to_owned(),
            node: node.clone(),
        })
        .or_else(|| {
            find(&RowKey::Node {
                server: server.to_owned(),
                node: node.clone(),
            })
        }),
        RowKey::StorageGroup { node, .. } => find(&RowKey::Node {
            server: server.to_owned(),
            node: node.clone(),
        }),
        RowKey::Node { .. } | RowKey::Server(_) => None,
    };
    fallback
        .or_else(|| find(&RowKey::Server(server.to_owned())))
        .or(Some(old_index.map_or(0, |i| i.min(rows.len() - 1))))
}

/// Expands servers and nodes the first time they are seen; storage
/// branches start collapsed. `seen` remembers them, so a row the user
/// collapsed stays collapsed through refreshes.
pub fn seed_expanded(
    servers: &[TreeServer<'_>],
    expanded: &mut HashSet<RowKey>,
    seen: &mut HashSet<RowKey>,
) {
    let mut open = |key: RowKey| {
        if seen.insert(key.clone()) {
            expanded.insert(key);
        }
    };
    for server in servers {
        open(RowKey::Server(server.id.to_owned()));
        for r in server.resources {
            if let Resource::Node { node, .. } | Resource::Guest { node, .. } = r {
                open(RowKey::Node {
                    server: server.id.to_owned(),
                    node: node.clone(),
                });
            }
        }
    }
}

/// Opens a closed row or closes an open one.
pub fn toggle(expanded: &mut HashSet<RowKey>, key: &RowKey) {
    if !expanded.remove(key) {
        expanded.insert(key.clone());
    }
}

/// What a key does on the selected row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeAction {
    Select(usize),
    Toggle(RowKey),
    Primary(RowKey),
    Nothing,
}

/// Enter: servers and the storage branch open and close; a node or a
/// guest gets its primary action (decided by the workspace); a storage pool
/// has none.
pub fn on_enter(row: &Row) -> TreeAction {
    match row.key {
        RowKey::Server(_) | RowKey::StorageGroup { .. } => TreeAction::Toggle(row.key.clone()),
        RowKey::Node { .. } | RowKey::Guest { .. } => TreeAction::Primary(row.key.clone()),
        RowKey::Storage { .. } => TreeAction::Nothing,
    }
}

/// The row `key` in the whole tree, collapsed rows and the filter aside:
/// its label and its ancestors' keys, server first. `None` when there is
/// no such row.
pub fn find_row(servers: &[TreeServer<'_>], key: &RowKey) -> Option<(String, Vec<RowKey>)> {
    fn walk(item: &Item, key: &RowKey, path: &mut Vec<RowKey>) -> Option<String> {
        if item.row.key == *key {
            return Some(item.row.label.clone());
        }
        path.push(item.row.key.clone());
        for child in &item.children {
            if let Some(label) = walk(child, key, path) {
                return Some(label);
            }
        }
        path.pop();
        None
    }
    let server = servers.iter().find(|s| s.id == key.server())?;
    let mut path = Vec::new();
    walk(&server_tree(server), key, &mut path).map(|label| (label, path))
}

/// ←: collapse an open row, else go to its parent.
pub fn on_left(rows: &[Row], i: usize) -> TreeAction {
    let Some(row) = rows.get(i) else {
        return TreeAction::Nothing;
    };
    if row.expanded {
        return TreeAction::Toggle(row.key.clone());
    }
    rows[..i]
        .iter()
        .rposition(|r| r.depth < row.depth)
        .map_or(TreeAction::Nothing, TreeAction::Select)
}

/// →: open a closed row, else go to its first child.
pub fn on_right(rows: &[Row], i: usize) -> TreeAction {
    let Some(row) = rows.get(i) else {
        return TreeAction::Nothing;
    };
    match (row.expandable, row.expanded) {
        (true, false) => TreeAction::Toggle(row.key.clone()),
        (true, true) if rows.get(i + 1).is_some_and(|r| r.depth > row.depth) => {
            TreeAction::Select(i + 1)
        }
        _ => TreeAction::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Externally tagged: `{"Guest": {"server": .., "vmid": ..}}`.
    #[test]
    fn row_key_round_trips_externally_tagged() {
        let keys = [
            RowKey::Server("s".into()),
            RowKey::Node {
                server: "s".into(),
                node: "n".into(),
            },
            RowKey::Guest {
                server: "s".into(),
                vmid: 101,
            },
            RowKey::StorageGroup {
                server: "s".into(),
                node: "n".into(),
            },
            RowKey::Storage {
                server: "s".into(),
                node: "n".into(),
                storage: "local".into(),
            },
        ];
        for k in keys {
            let json = serde_json::to_string(&k).unwrap();
            assert_eq!(serde_json::from_str::<RowKey>(&json).unwrap(), k);
        }
        let g = serde_json::to_value(RowKey::Guest {
            server: "s".into(),
            vmid: 7,
        })
        .unwrap();
        assert_eq!(g, serde_json::json!({"Guest": {"server": "s", "vmid": 7}}));
    }

    fn node(name: &str, status: &str) -> Resource {
        Resource::Node {
            node: name.into(),
            status: status.into(),
            cpu: Some(0.123),
            maxcpu: Some(8),
            mem: Some(3 * (1 << 30)),
            maxmem: Some(16 * (1 << 30)),
            uptime: None,
        }
    }

    fn guest(kind: GuestKind, vmid: u32, node: &str, name: &str, status: &str) -> Resource {
        Resource::Guest {
            kind,
            vmid,
            node: node.into(),
            name: Some(name.into()),
            status: status.into(),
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

    fn template(vmid: u32, node: &str, name: &str) -> Resource {
        Resource::Guest {
            kind: GuestKind::Qemu,
            vmid,
            node: node.into(),
            name: Some(name.into()),
            status: "stopped".into(),
            template: true,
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

    fn storage(node: &str, name: &str) -> Resource {
        Resource::Storage {
            node: node.into(),
            storage: name.into(),
            plugintype: Some("dir".into()),
            disk: Some(25),
            maxdisk: Some(100),
            status: Some("available".into()),
        }
    }

    fn lab() -> Vec<Resource> {
        vec![
            storage("pve2", "local"),
            guest(GuestKind::Lxc, 102, "pve1", "db", "running"),
            node("pve2", "online"),
            guest(GuestKind::Qemu, 100, "pve1", "web", "stopped"),
            template(9000, "pve1", "debian-tmpl"),
            node("pve1", "online"),
            guest(GuestKind::Qemu, 101, "pve1", "mail", "paused"),
            storage("pve1", "local-lvm"),
            storage("pve1", "local"),
            Resource::Other,
        ]
    }

    fn server<'a>(resources: &'a [Resource], pending: &'a HashSet<u32>) -> TreeServer<'a> {
        TreeServer {
            id: "s1",
            label: "Lab",
            resources,
            connecting: false,
            stale: false,
            cert_problem: false,
            error: None,
            last_update: Some("09:41".into()),
            pending,
            sessions: Box::leak(Box::default()),
        }
    }

    #[test]
    fn guest_row_shows_session_glyph() {
        let res = lab();
        let none = HashSet::new();
        let open = HashSet::from([101]);
        let servers = [TreeServer {
            sessions: &open,
            ..server(&res, &none)
        }];
        let rows = flatten(&servers, &all_expanded(&servers), "");
        let with: Vec<&str> = rows
            .iter()
            .filter(|r| r.session)
            .map(|r| r.label.as_str())
            .collect();
        assert_eq!(with, ["101 mail"], "only that guest's row");
        // Another server's sessions don't mark this one's rows.
        let plain = [server(&res, &none)];
        assert!(
            flatten(&plain, &all_expanded(&plain), "")
                .iter()
                .all(|r| !r.session)
        );
    }

    fn all_expanded(servers: &[TreeServer<'_>]) -> HashSet<RowKey> {
        let mut expanded = HashSet::new();
        seed_expanded(servers, &mut expanded, &mut HashSet::new());
        expanded
    }

    fn labels(rows: &[Row]) -> Vec<(u8, &str)> {
        rows.iter().map(|r| (r.depth, r.label.as_str())).collect()
    }

    fn sg(node: &str) -> RowKey {
        RowKey::StorageGroup {
            server: "s1".into(),
            node: node.into(),
        }
    }

    fn g(vmid: u32) -> RowKey {
        RowKey::Guest {
            server: "s1".into(),
            vmid,
        }
    }

    #[test]
    fn flatten_orders_nodes_guests_storage() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let mut expanded = all_expanded(&servers);
        expanded.insert(sg("pve1"));
        let rows = flatten(&servers, &expanded, "");
        assert_eq!(
            labels(&rows),
            vec![
                (0, "Lab"),
                (1, "pve1"),
                (2, "100 web"),
                (2, "101 mail"),
                (2, "102 db"),
                (2, "9000 debian-tmpl"),
                (2, "Storage"),
                (3, "local"),
                (3, "local-lvm"),
                (1, "pve2"),
                (2, "Storage"),
            ]
        );
        let by = |label: &str| rows.iter().find(|r| r.label == label).unwrap();
        assert_eq!(by("pve1").detail, "12% · 3.0/16.0 GiB");
        assert_eq!(by("pve1").status, RowStatus::Online);
        assert_eq!(by("local").detail, "dir · 25%");
        assert_eq!(by("100 web").status, RowStatus::Stopped);
        assert_eq!(by("101 mail").status, RowStatus::Paused);
        assert_eq!(by("102 db").status, RowStatus::Running);
        // The icon says VM or container; no text for it.
        assert_eq!(by("102 db").detail, "");
        assert_eq!(by("100 web").detail, "");
        assert_eq!(by("102 db").kind, RowKind::Container);
        assert_eq!(by("100 web").kind, RowKind::Vm);
        assert_eq!(by("Lab").kind, RowKind::Server);
        assert_eq!(by("pve1").kind, RowKind::Node);
        assert_eq!(by("local").kind, RowKind::Storage);
        assert_eq!(by(STORAGE_LABEL).kind, RowKind::StorageGroup);
        assert!(by("Lab").expandable && by("Lab").expanded);
        assert_eq!(by("Lab").status, RowStatus::Online);
        assert!(!by("102 db").expandable);
    }

    #[test]
    fn status_mapping_and_pending() {
        let res = vec![
            node("pve1", "offline"),
            guest(GuestKind::Qemu, 100, "pve1", "a", "running"),
            guest(GuestKind::Qemu, 101, "pve1", "b", "suspended"),
            Resource::Guest {
                kind: GuestKind::Lxc,
                vmid: 103,
                node: "pve1".into(),
                name: None,
                status: "stopped".into(),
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
            },
        ];
        let pending = HashSet::from([100]);
        let servers = [server(&res, &pending)];
        let rows = flatten(&servers, &all_expanded(&servers), "");
        let status: Vec<_> = rows.iter().map(|r| (r.label.as_str(), r.status)).collect();
        assert_eq!(
            status,
            vec![
                ("Lab", RowStatus::Online),
                ("pve1", RowStatus::Offline),
                ("100 a", RowStatus::Pending),
                ("101 b", RowStatus::Other),
                ("103", RowStatus::Stopped),
            ]
        );
    }

    #[test]
    fn guests_on_a_node_with_no_node_entry_still_show() {
        let res = vec![guest(GuestKind::Lxc, 105, "pve9", "x", "running")];
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let rows = flatten(&servers, &all_expanded(&servers), "");
        assert_eq!(labels(&rows), vec![(0, "Lab"), (1, "pve9"), (2, "105 x")]);
        assert_eq!(rows[1].status, RowStatus::None);
        assert_eq!(rows[1].detail, "");
    }

    #[test]
    fn templates_dimmed_storage_collapsed() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let rows = flatten(&servers, &all_expanded(&servers), "");
        let tmpl = rows.iter().find(|r| r.key == g(9000)).unwrap();
        assert!(tmpl.dimmed);
        assert_eq!(tmpl.detail, "template");
        assert!(rows.iter().filter(|r| r.key != g(9000)).all(|r| !r.dimmed));
        let group = rows.iter().find(|r| r.key == sg("pve1")).unwrap();
        assert!(group.expandable && !group.expanded);
        assert!(
            !rows.iter().any(|r| matches!(r.key, RowKey::Storage { .. })),
            "the storage branch starts collapsed"
        );

        // A collapsed node hides everything under it; a refresh keeps it so.
        let mut expanded = HashSet::new();
        let mut seen = HashSet::new();
        seed_expanded(&servers, &mut expanded, &mut seen);
        expanded.remove(&RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        });
        seed_expanded(&servers, &mut expanded, &mut seen);
        let rows = flatten(&servers, &expanded, "");
        assert_eq!(
            labels(&rows),
            vec![(0, "Lab"), (1, "pve1"), (1, "pve2"), (2, "Storage")]
        );
        assert!(rows[1].expandable && !rows[1].expanded);
    }

    #[test]
    fn filter_keeps_ancestors() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        // Even with everything collapsed, matches show with their ancestors.
        let collapsed = HashSet::new();

        let rows = flatten(&servers, &collapsed, "db");
        assert_eq!(
            labels(&rows),
            vec![(0, "Lab"), (1, "pve1"), (2, "102 db")],
            "debian-tmpl doesn't contain \"db\""
        );
        assert!(rows[0].expanded && rows[1].expanded);

        let rows = flatten(&servers, &collapsed, "102");
        assert_eq!(labels(&rows), vec![(0, "Lab"), (1, "pve1"), (2, "102 db")]);

        let rows = flatten(&servers, &collapsed, "LVM");
        assert_eq!(
            labels(&rows),
            vec![(0, "Lab"), (1, "pve1"), (2, "Storage"), (3, "local-lvm")]
        );

        assert!(flatten(&servers, &collapsed, "nothing").is_empty());
    }

    #[test]
    fn failed_poll_keeps_last_tree() {
        let res = lab();
        let none = HashSet::new();
        let ok = [server(&res, &none)];
        let before = flatten(&ok, &all_expanded(&ok), "");

        let stale = [TreeServer {
            stale: true,
            error: Some("pve.lan didn't answer within 10 seconds.".into()),
            ..server(&res, &none)
        }];
        let rows = flatten(&stale, &all_expanded(&stale), "");
        assert_eq!(labels(&rows), labels(&before), "same rows, never emptied");
        assert!(rows.iter().all(|r| r.dimmed));
        assert!(rows[0].detail.ends_with("offline · last update 09:41"));
        assert_eq!(rows[0].status, RowStatus::Offline);
        // The guests keep their last known status.
        assert_eq!(
            rows.iter().find(|r| r.key == g(102)).unwrap().status,
            RowStatus::Running
        );
    }

    /// A refused certificate keeps the server's last rows, dimmed, under
    /// the problem (fetched over a trusted connection): node shells and Set
    /// SSH address… don't depend on the API certificate.
    #[test]
    fn rows_survive_a_refused_certificate() {
        let res = lab();
        let none = HashSet::new();
        let fine = [server(&res, &none)];
        let before = flatten(&fine, &all_expanded(&fine), "");
        // Halted at once: not yet marked stale.
        let cert = [TreeServer {
            cert_problem: true,
            error: Some("The certificate for pve.lan changed.".into()),
            ..server(&res, &none)
        }];
        let rows = flatten(&cert, &all_expanded(&cert), "");
        assert_eq!(labels(&rows), labels(&before), "same rows, never emptied");
        assert!(rows.iter().all(|r| r.dimmed));
        assert!(rows[0].expandable && rows[0].expanded);
        assert_eq!(rows[0].detail, "The certificate for pve.lan changed.");
        assert!(
            rows.iter()
                .any(|r| matches!(&r.key, RowKey::Node { node, .. } if node == "pve1"))
        );
    }

    #[test]
    fn server_states_show_on_the_server_row() {
        let res = lab();
        let none = HashSet::new();
        let connecting = [TreeServer {
            connecting: true,
            resources: &[],
            last_update: None,
            ..server(&res, &none)
        }];
        let rows = flatten(&connecting, &all_expanded(&connecting), "");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].detail, "Connecting…");
        assert_eq!(rows[0].status, RowStatus::None);
        assert!(!rows[0].expandable);

        let copy = "The certificate for pve.lan changed. Expected AA, got BB. \
                    Xorp won't connect until you trust the new one from the server's menu.";
        let cert = [TreeServer {
            cert_problem: true,
            stale: true,
            error: Some(copy.into()),
            ..server(&res, &none)
        }];
        let rows = flatten(&cert, &all_expanded(&cert), "");
        assert_eq!(rows[0].detail, copy);
        assert_eq!(rows[0].status, RowStatus::Offline);
        assert!(rows.len() > 1, "the last rows stay under the problem");
        assert!(rows.iter().all(|r| r.dimmed));

        let no_secret = [TreeServer {
            error: Some("No API token in Keychain for Lab.".into()),
            resources: &[],
            last_update: None,
            ..server(&res, &none)
        }];
        let rows = flatten(&no_secret, &all_expanded(&no_secret), "");
        assert_eq!(rows[0].detail, "No API token in Keychain for Lab.");
        assert_eq!(rows[0].status, RowStatus::Offline);
    }

    #[test]
    fn keep_selection_survives_refresh_and_removal() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let expanded = all_expanded(&servers);
        let rows = flatten(&servers, &expanded, "");
        let at = |rows: &[Row], i: Option<usize>| rows[i.unwrap()].key.clone();
        let index = |rows: &[Row], key: &RowKey| rows.iter().position(|r| r.key == *key);

        assert_eq!(keep_selection(None, None, &rows), None);
        let i102 = index(&rows, &g(102));
        assert_eq!(
            at(&rows, keep_selection(Some(&g(102)), i102, &rows)),
            g(102)
        );

        // A refresh that adds a guest before it: same key, new index.
        let mut more = res.clone();
        more.push(guest(GuestKind::Qemu, 99, "pve1", "new", "running"));
        let servers = [server(&more, &none)];
        let moved = flatten(&servers, &expanded, "");
        let i = keep_selection(Some(&g(102)), i102, &moved);
        assert_eq!(at(&moved, i), g(102));
        assert_ne!(i, i102);

        // Guest 101 removed: the nearest VMID on that server.
        let fewer: Vec<_> = res
            .iter()
            .filter(|r| !matches!(r, Resource::Guest { vmid: 101, .. }))
            .cloned()
            .collect();
        let servers = [server(&fewer, &none)];
        let gone = flatten(&servers, &expanded, "");
        let i101 = index(&rows, &g(101));
        assert_eq!(
            at(&gone, keep_selection(Some(&g(101)), i101, &gone)),
            g(100)
        );

        // A storage entry gone: its branch.
        let st = RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: "zfs".into(),
        };
        assert_eq!(
            at(&rows, keep_selection(Some(&st), Some(8), &rows)),
            sg("pve1")
        );

        // A whole node gone: its server.
        let n = RowKey::Node {
            server: "s1".into(),
            node: "pve7".into(),
        };
        assert_eq!(
            at(&rows, keep_selection(Some(&n), Some(3), &rows)),
            RowKey::Server("s1".into())
        );
        assert_eq!(keep_selection(Some(&n), Some(3), &[]), None);
    }

    #[test]
    fn removed_server_selects_the_nearest_row() {
        let res = lab();
        let none = HashSet::new();
        let named = |id: &'static str, label: &'static str| TreeServer {
            id,
            label,
            ..server(&res, &none)
        };
        let three = [named("a", "A"), named("b", "B"), named("c", "C")];
        let expanded = all_expanded(&three);
        let before = flatten(&three, &expanded, "");
        let index = |rows: &[Row], key: &RowKey| rows.iter().position(|r| r.key == *key);

        // The middle server removed while its row was selected: the row
        // that took its place (C's), not the first row.
        let b = RowKey::Server("b".into());
        let b_guest = RowKey::Guest {
            server: "b".into(),
            vmid: 102,
        };
        let two = [named("a", "A"), named("c", "C")];
        let after = flatten(&two, &expanded, "");
        let i = keep_selection(Some(&b), index(&before, &b), &after);
        assert_eq!(after[i.unwrap()].key, RowKey::Server("c".into()));
        // One of its guests: the same place too, never row 0.
        let i = keep_selection(Some(&b_guest), index(&before, &b_guest), &after);
        assert_eq!(i, index(&before, &b_guest));
        assert_ne!(i, Some(0));

        // The last server removed: clamped to the last row left.
        let c = RowKey::Server("c".into());
        let i = keep_selection(Some(&c), index(&before, &c), &after[..3]);
        assert_eq!(i, Some(2));
        // No old index at all: the first row.
        assert_eq!(keep_selection(Some(&b), None, &after), Some(0));
    }

    #[test]
    fn enter_on_server_toggles() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let mut expanded = all_expanded(&servers);
        let rows = flatten(&servers, &expanded, "");
        let key = RowKey::Server("s1".into());
        assert_eq!(on_enter(&rows[0]), TreeAction::Toggle(key.clone()));
        let group = rows.iter().find(|r| r.key == sg("pve1")).unwrap();
        assert_eq!(on_enter(group), TreeAction::Toggle(sg("pve1")));
        assert_eq!(on_enter(&rows[1]), TreeAction::Primary(rows[1].key.clone()));
        let db = rows.iter().find(|r| r.key == g(102)).unwrap();
        assert_eq!(on_enter(db), TreeAction::Primary(g(102)));
        // A storage pool has no Enter of its own.
        expanded.insert(sg("pve1"));
        let rows = flatten(&servers, &expanded, "");
        let pool = rows
            .iter()
            .find(|r| matches!(r.key, RowKey::Storage { .. }))
            .unwrap();
        assert_eq!(on_enter(pool), TreeAction::Nothing);
        expanded.remove(&sg("pve1"));

        toggle(&mut expanded, &key);
        let rows = flatten(&servers, &expanded, "");
        assert_eq!(labels(&rows), vec![(0, "Lab")]);
        toggle(&mut expanded, &key);
        assert!(flatten(&servers, &expanded, "").len() > 1);
    }

    #[test]
    fn left_and_right_collapse_expand_and_walk() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let rows = flatten(&servers, &all_expanded(&servers), "");
        let server_key = RowKey::Server("s1".into());
        // pve1 at 1, 102 db at 4, pve1's storage branch at 6.
        assert_eq!(on_left(&rows, 4), TreeAction::Select(1));
        assert_eq!(on_left(&rows, 1), TreeAction::Toggle(rows[1].key.clone()));
        assert_eq!(on_left(&rows, 0), TreeAction::Toggle(server_key));
        assert_eq!(on_right(&rows, 1), TreeAction::Select(2));
        assert_eq!(on_right(&rows, 6), TreeAction::Toggle(sg("pve1")));
        assert_eq!(on_right(&rows, 4), TreeAction::Nothing);
    }

    /// Any row is found, collapsed or not, with its label and ancestors;
    /// a row that doesn't exist isn't.
    #[test]
    fn find_row_walks_the_whole_tree() {
        let res = lab();
        let none = HashSet::new();
        let servers = [server(&res, &none)];
        let server_key = RowKey::Server("s1".into());
        let pve1 = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(
            find_row(&servers, &server_key),
            Some(("Lab".to_owned(), vec![]))
        );
        assert_eq!(
            find_row(&servers, &g(102)),
            Some(("102 db".to_owned(), vec![server_key.clone(), pve1.clone()]))
        );
        let pool = RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: "local-lvm".into(),
        };
        assert_eq!(
            find_row(&servers, &pool),
            Some((
                "local-lvm".to_owned(),
                vec![server_key.clone(), pve1, sg("pve1")]
            ))
        );
        assert_eq!(find_row(&servers, &g(999)), None);
        assert_eq!(find_row(&servers, &RowKey::Server("s2".into())), None);
    }
}
