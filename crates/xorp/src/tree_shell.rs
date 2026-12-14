//! Opening shells from the resource tree, pure: which SSH address a node is
//! reached at ([`ssh_address`]), what a node session is ([`NodeOrigin`]),
//! what Enter on a row does ([`primary_action`]), when a restored node that
//! waits for its server opens ([`wait_step`]), which saved nodes and detail
//! tabs come back ([`restore_list`]), what a node's queued containers do as its connect
//! ends ([`queued_step`]), what removing a server does to the open nodes
//! ([`removal_plan`]) and when "Start and enter" enters ([`start_finished`]).

use proxmox_api::{ClusterNode, GuestKind, Resource, Upid};

use crate::container_picker::Container;
use crate::node::NodeState;
use crate::servers::TaskOutcome;
use crate::settings::{OpenNode, ServerConfig, Settings};
use crate::tree::RowKey;

/// Hosts compare as typed, trimmed and lowercased: `PVE1 ` is `pve1`.
pub fn host_key(host: &str) -> String {
    host.trim().to_lowercase()
}

/// The SSH address for `node` of a server: the override, else the server's
/// own host for the node it is (`local`), else the node's cluster IP.
pub fn ssh_address(config: &ServerConfig, nodes: &[ClusterNode], node: &str) -> Option<String> {
    match config.node_overrides.get(node) {
        Some(host) => Some(host.clone()),
        None => derived_address(config, nodes, node),
    }
}

/// The SSH address for `node` without its override: the server's own host
/// for the node it is (`local`), else the node's cluster IP.
pub fn derived_address(config: &ServerConfig, nodes: &[ClusterNode], node: &str) -> Option<String> {
    let entry = nodes.iter().find(|n| n.name == node)?;
    if entry.local {
        Some(config.host.clone())
    } else {
        entry.ip.clone()
    }
}

/// What a node session is, for "already open", labels and restore. A tree
/// node and an SSH-only node never match, even at the same address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeOrigin {
    /// Opened through the connect view: the host as typed.
    Ssh { host: String },
    /// A node of a configured server: its id and the Proxmox node name.
    Tree { server: String, node: String },
    /// An SSH session to a guest of a configured server, reached at an
    /// address resolved as it connects ([`guest_hosts`]).
    Guest { server: String, vmid: u32 },
}

impl NodeOrigin {
    /// The tab label: the Proxmox node name, or the host as typed. A
    /// guest's label is its name, which only the server's data knows: the
    /// session holds it ([`crate::node::NodeSession::label`]); here it is
    /// [`guest_name`]'s fallback, the VMID's text, so never empty.
    pub fn label(&self) -> std::borrow::Cow<'_, str> {
        match self {
            NodeOrigin::Ssh { host } => host.as_str().into(),
            NodeOrigin::Tree { node, .. } => node.as_str().into(),
            NodeOrigin::Guest { vmid, .. } => guest_name(None, *vmid).into(),
        }
    }

    /// The same session: SSH hosts compared as [`host_key`], tree nodes by
    /// server and node.
    pub fn same_session(&self, other: &NodeOrigin) -> bool {
        match (self, other) {
            (NodeOrigin::Ssh { host: a }, NodeOrigin::Ssh { host: b }) => {
                host_key(a) == host_key(b)
            }
            (NodeOrigin::Tree { server, node }, other) => other.is_tree(server, node),
            (NodeOrigin::Guest { server, vmid }, other) => other.is_guest(server, *vmid),
            _ => false,
        }
    }

    /// The SSH session to guest `vmid` of server `server`.
    pub fn is_guest(&self, server: &str, vmid: u32) -> bool {
        matches!(self, NodeOrigin::Guest { server: s, vmid: v } if s == server && *v == vmid)
    }

    /// The tree node `node` of server `server`.
    pub fn is_tree(&self, server: &str, node: &str) -> bool {
        matches!(self, NodeOrigin::Tree { server: s, node: n } if s == server && n == node)
    }

    pub fn open_node(&self) -> OpenNode {
        match self {
            NodeOrigin::Ssh { host } => OpenNode::Ssh(host.clone()),
            NodeOrigin::Tree { server, node } => OpenNode::Tree {
                server: server.clone(),
                node: node.clone(),
            },
            NodeOrigin::Guest { server, vmid } => OpenNode::Guest {
                server: server.clone(),
                guest: *vmid,
            },
        }
    }

    /// The origin a saved entry reopens as. A detail tab is no node
    /// session: see [`Restored`].
    pub fn from_open_node(entry: &OpenNode) -> Option<NodeOrigin> {
        match entry {
            OpenNode::Ssh(host) => Some(NodeOrigin::Ssh { host: host.clone() }),
            OpenNode::Tree { server, node } => Some(NodeOrigin::Tree {
                server: server.clone(),
                node: node.clone(),
            }),
            OpenNode::Guest { server, guest } => Some(NodeOrigin::Guest {
                server: server.clone(),
                vmid: *guest,
            }),
            OpenNode::Detail { .. } | OpenNode::NodeDetail { .. } => None,
        }
    }
}

/// A guest's name as a session is labelled: its name, else its VMID.
pub fn guest_name(name: Option<&str>, vmid: u32) -> String {
    match name.map(str::trim) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => vmid.to_string(),
    }
}

/// A guest session's status text while it has no address to try.
pub fn guest_waiting_text(name: &str) -> String {
    format!("Waiting for an address for {name}…")
}

/// A guest session's status as it moves on from an address it couldn't
/// reach.
pub fn failover_text(addr: &str, next: &str) -> String {
    format!("Couldn't reach {addr}, trying {next}…")
}

/// The status action a guest session offers once its login was refused.
pub const CHANGE_USER: &str = "Change user…";

/// The button and refusal text for SSH to a guest that isn't running.
pub const START_GUEST_FIRST: &str = "Start the guest first.";

/// One address to try for a guest session, and the SSH host input that
/// reaches it there as the guest's user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestHost {
    /// As the status shows it: the address, or the override as typed.
    pub addr: String,
    /// `{user}@{addr}`: the user given in the input wins over ssh_config's
    /// `User`, as `ssh user@host` does.
    pub host: String,
}

/// The host inputs for `candidates` ([`crate::guest_addr::ssh_candidates`]'s
/// answer), in order, logging in as `user`.
pub fn guest_hosts(user: &str, candidates: &[String]) -> Vec<GuestHost> {
    candidates
        .iter()
        .map(|addr| GuestHost {
            addr: addr.clone(),
            host: format!("{user}@{addr}"),
        })
        .collect()
}

/// A restored tree node's status text until its address is known.
pub fn waiting_text(server_label: &str) -> String {
    format!("Waiting for {server_label}…")
}

/// A tree node with no SSH address (no override, no cluster IP).
pub fn no_address_text(node: &str) -> String {
    format!("{node} has no SSH address. Set one with Set SSH address… in its menu (⌘↩).")
}

/// What a waiting tree node does as its server's data comes in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitStep {
    /// Keep waiting: not waiting at all, or the server's nodes aren't known
    /// yet.
    Stay,
    /// Connect to this address.
    Open(String),
    /// The server knows its nodes but this one has no address: say so, and
    /// keep waiting for an override.
    NoAddress,
}

/// `address` is [`ssh_address`]'s answer now; `nodes_known`: the server's
/// `/cluster/status` has been read.
pub fn wait_step(state: &NodeState, address: Option<String>, nodes_known: bool) -> WaitStep {
    if !matches!(state, NodeState::Waiting { .. }) {
        return WaitStep::Stay;
    }
    match address {
        Some(address) => WaitStep::Open(address),
        None if nodes_known => WaitStep::NoAddress,
        None => WaitStep::Stay,
    }
}

/// A guest row's data, from `/cluster/resources`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestInfo<'a> {
    pub kind: GuestKind,
    pub vmid: u32,
    pub node: &'a str,
    pub name: Option<&'a str>,
    pub status: &'a str,
    pub template: bool,
}

impl<'a> GuestInfo<'a> {
    /// `resource`'s data, if it is a guest.
    pub fn of(resource: &'a Resource) -> Option<GuestInfo<'a>> {
        match resource {
            Resource::Guest {
                kind,
                vmid,
                node,
                name,
                status,
                template,
                ..
            } => Some(GuestInfo {
                kind: *kind,
                vmid: *vmid,
                node,
                name: name.as_deref(),
                status,
                template: *template,
            }),
            _ => None,
        }
    }

    /// Guest `vmid` among `resources`.
    pub fn find(resources: &'a [Resource], vmid: u32) -> Option<GuestInfo<'a>> {
        resources
            .iter()
            .filter_map(GuestInfo::of)
            .find(|g| g.vmid == vmid)
    }

    /// As the container picker lists it.
    pub fn container(&self) -> Container {
        Container {
            vmid: self.vmid,
            status: self.status.to_owned(),
            name: self.name.unwrap_or_default().to_owned(),
        }
    }
}

/// Enter (or a double click) on a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Primary {
    /// Open or focus the node's shell.
    Shell { server: String, node: String },
    /// Open or focus the guest's detail tab: any guest, VM or container,
    /// running or not, templates too. (A running container's `pct enter`
    /// is its menu's Shell (pct enter) now.)
    Detail { server: String, vmid: u32 },
    /// Open or focus the node's detail tab (⌘I on a node row).
    NodeDetail { server: String, node: String },
    /// Nothing here (a server toggles in the sidebar; storage; a guest
    /// that is gone).
    Nothing,
}

/// What Enter does on `key`; `guest` is the row's guest, if it is one.
pub fn primary_action(key: &RowKey, guest: Option<GuestInfo<'_>>) -> Primary {
    match (key, guest) {
        (RowKey::Node { server, node }, _) => Primary::Shell {
            server: server.clone(),
            node: node.clone(),
        },
        (RowKey::Guest { server, vmid }, Some(_)) => Primary::Detail {
            server: server.clone(),
            vmid: *vmid,
        },
        _ => Primary::Nothing,
    }
}

/// What ⌘I does on `key`: a node row's detail tab, a guest row's detail
/// tab (`guest` is the row's guest, if it still exists); nothing on any
/// other row.
pub fn details_action(key: &RowKey, guest: Option<GuestInfo<'_>>) -> Primary {
    match (key, guest) {
        (RowKey::Node { server, node }, _) => Primary::NodeDetail {
            server: server.clone(),
            node: node.clone(),
        },
        (RowKey::Guest { .. }, Some(_)) => primary_action(key, guest),
        _ => Primary::Nothing,
    }
}

/// A saved entry that comes back on launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restored {
    /// A node session.
    Node(NodeOrigin),
    /// A guest's detail tab; it waits for its server's data.
    Detail { server: String, vmid: u32 },
    /// A node's detail tab; it waits for its server's data.
    NodeDetail { server: String, node: String },
}

impl Restored {
    /// The entry it saves as.
    pub fn open_node(&self) -> OpenNode {
        match self {
            Restored::Node(origin) => origin.open_node(),
            Restored::Detail { server, vmid } => OpenNode::Detail {
                server: server.clone(),
                detail: *vmid,
            },
            Restored::NodeDetail { server, node } => OpenNode::NodeDetail {
                server: server.clone(),
                node_detail: node.clone(),
            },
        }
    }
}

/// The saved open nodes, guest sessions and detail tabs that come back, in
/// order: those of a server that was removed are dropped.
pub fn restorable(saved: &[OpenNode], server_exists: impl Fn(&str) -> bool) -> Vec<Restored> {
    saved
        .iter()
        .filter_map(|entry| match entry {
            OpenNode::Ssh(_) => NodeOrigin::from_open_node(entry).map(Restored::Node),
            OpenNode::Tree { server, .. } | OpenNode::Guest { server, .. }
                if server_exists(server) =>
            {
                NodeOrigin::from_open_node(entry).map(Restored::Node)
            }
            OpenNode::Detail { server, detail } if server_exists(server) => {
                Some(Restored::Detail {
                    server: server.clone(),
                    vmid: *detail,
                })
            }
            OpenNode::NodeDetail {
                server,
                node_detail,
            } if server_exists(server) => Some(Restored::NodeDetail {
                server: server.clone(),
                node: node_detail.clone(),
            }),
            OpenNode::Tree { .. }
            | OpenNode::Detail { .. }
            | OpenNode::NodeDetail { .. }
            | OpenNode::Guest { .. } => None,
        })
        .collect()
}

/// The open nodes and detail tabs to bring back on launch from `saved`, in
/// order: a host listed twice (a hand-edited file) once, and tree nodes and
/// detail tabs only of servers in that same file's `servers`.
pub fn restore_list(saved: &Settings) -> Vec<Restored> {
    let mut deduped = Settings::default();
    deduped.set_open_nodes(&saved.open_nodes);
    restorable(&deduped.open_nodes, |id| {
        saved.servers.iter().any(|s| s.id == id)
    })
}

/// The running-or-not LXC containers of `node`, as the tree lists them
/// (templates left out): the container picker's list for a tree node.
pub fn tree_containers(resources: &[Resource], node: &str) -> Vec<Container> {
    resources
        .iter()
        .filter_map(GuestInfo::of)
        .filter(|g| g.kind == GuestKind::Lxc && !g.template && g.node == node)
        .map(|g| g.container())
        .collect()
}

/// What a node's queued containers (entered once it attaches) do when its
/// state changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueStep {
    /// Attached: open them now.
    Open,
    /// A plain shell: they can't open; say why, and drop them.
    Blocked,
    /// The connect ended (disconnected, or tmux exited): drop them.
    Drop,
    /// Still on the way (waiting, connecting, or stopped at a host key
    /// whose prompt is about to show): keep them.
    Keep,
}

/// See [`QueueStep`]. `prompt_pending`: the node stopped at its host key
/// and the connect overlay's prompt for it is about to show. A node that
/// stops there with no prompt coming (a restored one) drops them, and so
/// does a cancelled prompt ([`prompt_cancelled`]).
pub fn queued_step(state: &NodeState, prompt_pending: bool) -> QueueStep {
    match state {
        NodeState::Attached => QueueStep::Open,
        NodeState::Plain { .. } => QueueStep::Blocked,
        NodeState::Disconnected { .. } if prompt_pending => QueueStep::Keep,
        NodeState::Disconnected { .. } | NodeState::Ended { .. } => QueueStep::Drop,
        NodeState::Waiting { .. } | NodeState::Connecting => QueueStep::Keep,
    }
}

/// The host key prompt for `host` was cancelled: which of the open nodes,
/// given as their SSH host and whether they wait on their host key, drop
/// their queued containers (those it was for).
pub fn prompt_cancelled<'a>(
    host: &str,
    nodes: impl IntoIterator<Item = (&'a str, bool)>,
) -> Vec<bool> {
    let key = host_key(host);
    nodes
        .into_iter()
        .map(|(node_host, needs_trust)| needs_trust && host_key(node_host) == key)
        .collect()
}

/// What removing a server does to one open node session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    /// Not one of the server's nodes.
    Keep,
    /// One of its tree nodes or guest sessions with no shell yet (waiting
    /// for an address): closed.
    Close,
    /// One of its tree nodes or guest sessions with a shell: stays open, as
    /// an SSH-only node at this address (its current one), so no shell is
    /// killed.
    Ssh(String),
}

/// [`Removal`] for each open node, given as its origin, state and current
/// SSH host, when server `server` is removed.
pub fn removal_plan<'a>(
    nodes: impl IntoIterator<Item = (&'a NodeOrigin, &'a NodeState, &'a str)>,
    server: &str,
) -> Vec<Removal> {
    nodes
        .into_iter()
        .map(|(origin, state, host)| match origin {
            NodeOrigin::Tree { server: s, .. } | NodeOrigin::Guest { server: s, .. }
                if s == server =>
            {
                if matches!(state, NodeState::Waiting { .. }) || host.trim().is_empty() {
                    Removal::Close
                } else {
                    Removal::Ssh(host.to_owned())
                }
            }
            _ => Removal::Keep,
        })
        .collect()
}

/// A container to enter once its Start task ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartWait {
    pub server: String,
    pub node: String,
    pub container: Container,
    /// The Start task, once its call answered ([`start_begun`]).
    pub upid: Option<Upid>,
}

/// The Start call for guest `vmid` of `server` answered with task `upid`:
/// the guest's wait (one still without a task) follows that task.
pub fn start_begun(waits: &mut [StartWait], server: &str, vmid: u32, upid: &Upid) {
    if let Some(wait) = waits
        .iter_mut()
        .find(|w| w.server == server && w.container.vmid == vmid && w.upid.is_none())
    {
        wait.upid = Some(upid.clone());
    }
}

/// A task of `server` ended: `upid`, for guest `vmid` (or a power call for
/// `vmid` failed before it became a task: no `upid`, `outcome`
/// [`TaskOutcome::Failed`]). The wait it settles (with a `upid`, the one
/// following that task; without, one for `vmid` still without a task) is
/// dropped, and returned if the task ended OK (with or without warnings),
/// to enter.
pub fn start_finished(
    waits: &mut Vec<StartWait>,
    server: &str,
    upid: Option<&Upid>,
    vmid: Option<u32>,
    outcome: &TaskOutcome,
) -> Option<StartWait> {
    let ours = |w: &StartWait| w.server == server;
    let i = match upid {
        Some(upid) => waits
            .iter()
            .position(|w| ours(w) && w.upid.as_ref() == Some(upid)),
        None => {
            let vmid = vmid?;
            waits
                .iter()
                .position(|w| ours(w) && w.upid.is_none() && w.container.vmid == vmid)
        }
    }?;
    let wait = waits.remove(i);
    matches!(outcome, TaskOutcome::Ok | TaskOutcome::Warnings(_)).then_some(wait)
}

/// Server `server` was removed, or edited to another endpoint: its tasks
/// will never report, so its waits are dropped.
pub fn forget_waits(waits: &mut Vec<StartWait>, server: &str) {
    waits.retain(|w| w.server != server);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn config() -> ServerConfig {
        ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "100.64.0.1".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: BTreeMap::new(),
            guests: Default::default(),
        }
    }

    fn cluster_node(name: &str, ip: Option<&str>, local: bool) -> ClusterNode {
        ClusterNode {
            name: name.into(),
            ip: ip.map(Into::into),
            local,
            online: true,
        }
    }

    fn tree(server: &str, node: &str) -> NodeOrigin {
        NodeOrigin::Tree {
            server: server.into(),
            node: node.into(),
        }
    }

    fn ssh(host: &str) -> NodeOrigin {
        NodeOrigin::Ssh { host: host.into() }
    }

    #[test]
    fn ssh_address_rules() {
        let mut c = config();
        c.node_overrides.insert("pve3".into(), "pve3.lan".into());
        // The override wins even over the local node's server host.
        c.node_overrides.insert("pve5".into(), "root@pve5".into());
        let nodes = vec![
            cluster_node("pve1", Some("10.0.0.1"), true),
            cluster_node("pve2", Some("10.0.0.2"), false),
            cluster_node("pve3", Some("10.0.0.3"), false),
            cluster_node("pve4", None, false),
            cluster_node("pve5", Some("10.0.0.5"), true),
        ];
        let at = |n| ssh_address(&c, &nodes, n);
        assert_eq!(at("pve1").as_deref(), Some("100.64.0.1"), "local: host");
        assert_eq!(at("pve2").as_deref(), Some("10.0.0.2"), "cluster IP");
        assert_eq!(at("pve3").as_deref(), Some("pve3.lan"), "override");
        assert_eq!(at("pve5").as_deref(), Some("root@pve5"), "override first");
        assert_eq!(at("pve4"), None, "no IP");
        assert_eq!(at("nope"), None, "unknown node");
        // An override works before the cluster status is read.
        assert_eq!(ssh_address(&c, &[], "pve3").as_deref(), Some("pve3.lan"));
        assert_eq!(ssh_address(&c, &[], "pve1"), None);
        // Without the override: what the cluster says.
        assert_eq!(
            derived_address(&c, &nodes, "pve3").as_deref(),
            Some("10.0.0.3")
        );
        assert_eq!(
            derived_address(&c, &nodes, "pve5").as_deref(),
            Some("100.64.0.1")
        );
        assert_eq!(derived_address(&c, &nodes, "pve4"), None);
    }

    #[test]
    fn origin_label_and_identity() {
        assert_eq!(tree("s1", "pve1").label(), "pve1");
        assert_eq!(ssh("root@10.0.0.5").label(), "root@10.0.0.5");

        // Tree: by server and node, never by address.
        assert!(tree("s1", "pve1").same_session(&tree("s1", "pve1")));
        assert!(!tree("s1", "pve1").same_session(&tree("s2", "pve1")));
        assert!(!tree("s1", "pve1").same_session(&tree("s1", "pve2")));
        // SSH: by host as typed, trimmed and lowercased.
        assert!(ssh("PVE1 ").same_session(&ssh("pve1")));
        assert!(!ssh("pve1").same_session(&ssh("pve2")));
        // A tree node and an SSH node at the same host: different sessions.
        assert!(!tree("s1", "pve1").same_session(&ssh("pve1")));
        assert!(!ssh("pve1").same_session(&tree("s1", "pve1")));

        assert!(tree("s1", "pve1").is_tree("s1", "pve1"));
        assert!(!tree("s1", "pve1").is_tree("s1", "pve2"));
        assert!(!ssh("pve1").is_tree("s1", "pve1"));

        for origin in [tree("s1", "pve1"), ssh("pve1")] {
            assert_eq!(
                NodeOrigin::from_open_node(&origin.open_node()),
                Some(origin)
            );
        }
        assert_eq!(
            tree("s1", "pve1").open_node(),
            OpenNode::Tree {
                server: "s1".into(),
                node: "pve1".into()
            }
        );
        assert_eq!(ssh("pve1").open_node(), OpenNode::Ssh("pve1".into()));
    }

    #[test]
    fn tree_node_waits_for_address() {
        let waiting = NodeState::Waiting {
            reason: waiting_text("Lab"),
        };
        assert_eq!(
            waiting.clone(),
            NodeState::Waiting {
                reason: "Waiting for Lab…".into()
            }
        );
        assert_eq!(wait_step(&waiting, None, false), WaitStep::Stay);
        assert_eq!(
            wait_step(&waiting, Some("10.0.0.2".into()), false),
            WaitStep::Open("10.0.0.2".into()),
            "an override opens before the nodes are known"
        );
        assert_eq!(
            wait_step(&waiting, Some("10.0.0.2".into()), true),
            WaitStep::Open("10.0.0.2".into())
        );
        assert_eq!(wait_step(&waiting, None, true), WaitStep::NoAddress);
        // Only a waiting node opens.
        for state in [
            NodeState::Connecting,
            NodeState::Attached,
            NodeState::Disconnected { reason: "x".into() },
        ] {
            assert_eq!(wait_step(&state, Some("h".into()), true), WaitStep::Stay);
        }
        // Waiting can't be reconnected (⌘W closes it instead).
        assert!(!waiting.can_reconnect());
        assert_eq!(
            no_address_text("pve4"),
            "pve4 has no SSH address. Set one with Set SSH address… in its menu (⌘↩)."
        );
    }

    fn guest<'a>(kind: GuestKind, status: &'a str, template: bool) -> GuestInfo<'a> {
        GuestInfo {
            kind,
            vmid: 101,
            node: "pve2",
            name: Some("web"),
            status,
            template,
        }
    }

    /// M3's Enter on a running container ran `pct enter`; in M4 Enter on
    /// any guest opens its detail tab (`pct enter` is a menu item now).
    #[test]
    fn container_primary_action() {
        let key = RowKey::Guest {
            server: "s1".into(),
            vmid: 101,
        };
        let primary = |g| primary_action(&key, Some(g));
        let detail = Primary::Detail {
            server: "s1".into(),
            vmid: 101,
        };
        for (kind, status, template) in [
            (GuestKind::Lxc, "running", false),
            (GuestKind::Lxc, "stopped", false),
            (GuestKind::Lxc, "paused", false),
            (GuestKind::Lxc, "running", true),
            (GuestKind::Qemu, "running", false),
            (GuestKind::Qemu, "stopped", true),
        ] {
            assert_eq!(
                primary(guest(kind, status, template)),
                detail,
                "{kind:?} {status} {template}"
            );
        }
        assert_eq!(primary_action(&key, None), Primary::Nothing, "gone");

        let node = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(
            primary_action(&node, None),
            Primary::Shell {
                server: "s1".into(),
                node: "pve1".into()
            }
        );
        assert_eq!(
            primary_action(&RowKey::Server("s1".into()), None),
            Primary::Nothing
        );
        let storage = RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: "local".into(),
        };
        assert_eq!(primary_action(&storage, None), Primary::Nothing);
        let group = RowKey::StorageGroup {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(primary_action(&group, None), Primary::Nothing);
    }

    /// Enter opens the detail tab of a running container, a stopped VM and
    /// a template alike.
    #[test]
    fn enter_on_any_guest_opens_detail() {
        let key = RowKey::Guest {
            server: "s1".into(),
            vmid: 101,
        };
        let detail = Primary::Detail {
            server: "s1".into(),
            vmid: 101,
        };
        let running_ct = guest(GuestKind::Lxc, "running", false);
        let stopped_vm = guest(GuestKind::Qemu, "stopped", false);
        let template = guest(GuestKind::Qemu, "stopped", true);
        for g in [running_ct, stopped_vm, template] {
            assert_eq!(primary_action(&key, Some(g)), detail, "{g:?}");
        }
    }

    /// ⌘I: a node row's detail tab, a guest row's detail tab; nothing for a
    /// gone guest, a server or storage.
    #[test]
    fn cmd_i_action() {
        let node = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        assert_eq!(
            details_action(&node, None),
            Primary::NodeDetail {
                server: "s1".into(),
                node: "pve1".into()
            }
        );
        let key = RowKey::Guest {
            server: "s1".into(),
            vmid: 101,
        };
        let g = guest(GuestKind::Qemu, "stopped", true);
        assert_eq!(
            details_action(&key, Some(g)),
            Primary::Detail {
                server: "s1".into(),
                vmid: 101
            }
        );
        assert_eq!(details_action(&key, None), Primary::Nothing, "gone");
        assert_eq!(
            details_action(&RowKey::Server("s1".into()), None),
            Primary::Nothing
        );
        let storage = RowKey::Storage {
            server: "s1".into(),
            node: "pve1".into(),
            storage: "local".into(),
        };
        assert_eq!(details_action(&storage, None), Primary::Nothing);
    }

    /// A node detail entry comes back; one of a removed server is dropped.
    #[test]
    fn restorable_brings_node_tabs_back() {
        let saved = [
            OpenNode::NodeDetail {
                server: "s1".into(),
                node_detail: "pve1".into(),
            },
            OpenNode::NodeDetail {
                server: "gone".into(),
                node_detail: "pve1".into(),
            },
        ];
        let restored = restorable(&saved, |id| id == "s1");
        assert_eq!(
            restored,
            vec![Restored::NodeDetail {
                server: "s1".into(),
                node: "pve1".into()
            }]
        );
        assert_eq!(restored[0].open_node(), saved[0]);
    }

    /// Detail entries come back in order with the nodes; one of a removed
    /// server is dropped; guest sessions are skipped (Task 8).
    #[test]
    fn restorable_brings_detail_tabs_back() {
        let saved = [
            OpenNode::Ssh("pve1".into()),
            OpenNode::Detail {
                server: "s1".into(),
                detail: 101,
            },
            OpenNode::Detail {
                server: "gone".into(),
                detail: 102,
            },
            OpenNode::Guest {
                server: "s1".into(),
                guest: 103,
            },
            tree("s1", "pve1").open_node(),
        ];
        let restored = restorable(&saved, |id| id == "s1");
        assert_eq!(
            restored,
            vec![
                Restored::Node(ssh("pve1")),
                Restored::Detail {
                    server: "s1".into(),
                    vmid: 101
                },
                Restored::Node(guest_origin("s1", 103)),
                Restored::Node(tree("s1", "pve1")),
            ]
        );
        assert_eq!(restored[1].open_node(), saved[1]);
        assert_eq!(restored[2].open_node(), saved[3]);
    }

    fn guest_origin(server: &str, vmid: u32) -> NodeOrigin {
        NodeOrigin::Guest {
            server: server.into(),
            vmid,
        }
    }

    /// A guest session is its own kind: never the same as a tree node or
    /// an SSH host, saved as a guest entry, restored only while its server
    /// exists, and closed or kept as an SSH node when the server goes.
    #[test]
    fn guest_origin_identity_and_restore() {
        let g = guest_origin("s1", 101);
        assert_eq!(g.label(), "101", "the name lives in the session");
        assert!(g.same_session(&guest_origin("s1", 101)));
        assert!(!g.same_session(&guest_origin("s1", 102)));
        assert!(!g.same_session(&guest_origin("s2", 101)));
        for other in [tree("s1", "pve1"), tree("s1", "101"), ssh("101"), ssh("s1")] {
            assert!(!g.same_session(&other), "{other:?}");
            assert!(!other.same_session(&g), "{other:?}");
        }
        assert!(g.is_guest("s1", 101));
        assert!(!tree("s1", "pve1").is_guest("s1", 101));
        assert_eq!(
            g.open_node(),
            OpenNode::Guest {
                server: "s1".into(),
                guest: 101
            }
        );
        assert_eq!(NodeOrigin::from_open_node(&g.open_node()), Some(g.clone()));
        let saved = [g.open_node(), guest_origin("gone", 7).open_node()];
        assert_eq!(
            restorable(&saved, |id| id == "s1"),
            vec![Restored::Node(g.clone())]
        );

        let waiting = NodeState::Waiting {
            reason: guest_waiting_text("web"),
        };
        let attached = NodeState::Attached;
        let other = guest_origin("s2", 101);
        let nodes = [
            (&g, &attached, "root@10.0.0.5"),
            (&g, &waiting, ""),
            (&other, &attached, "root@10.0.0.6"),
        ];
        assert_eq!(
            removal_plan(nodes, "s1"),
            vec![
                Removal::Ssh("root@10.0.0.5".into()),
                Removal::Close,
                Removal::Keep
            ]
        );
    }

    #[test]
    fn guest_copy_and_hosts() {
        assert_eq!(guest_name(Some("web"), 101), "web");
        assert_eq!(guest_name(Some(" "), 101), "101");
        assert_eq!(guest_name(None, 101), "101");
        assert_eq!(guest_waiting_text("web"), "Waiting for an address for web…");
        assert_eq!(
            failover_text("100.101.2.3", "192.168.1.40"),
            "Couldn't reach 100.101.2.3, trying 192.168.1.40…"
        );
        assert_eq!(CHANGE_USER, "Change user…");
        assert_eq!(START_GUEST_FIRST, "Start the guest first.");
        let hosts = guest_hosts(
            "root",
            &["100.101.2.3".into(), "2001:db8::40".into(), "h:2222".into()],
        );
        assert_eq!(
            hosts.iter().map(|h| h.host.as_str()).collect::<Vec<_>>(),
            ["root@100.101.2.3", "root@2001:db8::40", "root@h:2222"]
        );
        assert_eq!(hosts[1].addr, "2001:db8::40");
        // The input's user wins; a bare IPv6 address parses as a host.
        for (h, (user, host, port)) in hosts.iter().zip([
            ("root", "100.101.2.3", None),
            ("root", "2001:db8::40", None),
            ("root", "h", Some(2222)),
        ]) {
            let (u, parsed, p) = xorp_ssh::parse_input(&h.host).unwrap();
            assert_eq!((u.as_deref(), parsed.as_str(), p), (Some(user), host, port));
        }
    }

    #[test]
    fn open_nodes_save_tree_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xorp").join("settings.json");
        let origins = [
            ssh("pve1"),
            tree("s1", "pve1"),
            tree("gone", "pve9"),
            ssh("pve2"),
        ];
        let saved: Vec<OpenNode> = origins.iter().map(NodeOrigin::open_node).collect();
        assert_eq!(
            saved,
            vec![
                OpenNode::Ssh("pve1".into()),
                OpenNode::Tree {
                    server: "s1".into(),
                    node: "pve1".into()
                },
                OpenNode::Tree {
                    server: "gone".into(),
                    node: "pve9".into()
                },
                OpenNode::Ssh("pve2".into()),
            ]
        );
        let mut settings = crate::settings::Settings::default();
        settings.set_open_nodes(&saved);
        settings.save(&path).unwrap();
        let loaded = crate::settings::Settings::load(&path).unwrap();
        assert_eq!(loaded.open_nodes, saved, "tree entries survive a save");

        // Restore: the removed server's node is dropped, the rest in order.
        let restored = restorable(&loaded.open_nodes, |id| id == "s1");
        assert_eq!(
            restored,
            vec![
                Restored::Node(ssh("pve1")),
                Restored::Node(tree("s1", "pve1")),
                Restored::Node(ssh("pve2"))
            ]
        );
        // Saving what was restored keeps the tree entry.
        assert_eq!(restored[1].open_node(), tree("s1", "pve1").open_node());
    }

    fn lxc(vmid: u32, node: &str, status: &str, template: bool) -> Resource {
        Resource::Guest {
            kind: GuestKind::Lxc,
            vmid,
            node: node.into(),
            name: Some(format!("ct{vmid}")),
            status: status.into(),
            template,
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

    #[test]
    fn tree_containers_lists_the_nodes_lxcs() {
        let resources = vec![
            lxc(100, "pve1", "running", false),
            lxc(101, "pve1", "stopped", false),
            lxc(102, "pve2", "running", false),
            lxc(103, "pve1", "stopped", true),
            Resource::Guest {
                kind: GuestKind::Qemu,
                vmid: 104,
                node: "pve1".into(),
                name: None,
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
            },
            Resource::Other,
        ];
        let list = tree_containers(&resources, "pve1");
        assert_eq!(
            list.iter().map(|c| c.vmid).collect::<Vec<_>>(),
            vec![100, 101]
        );
        assert!(list[0].is_running());
        assert_eq!(list[0].window_name(), "100 ct100");
        assert_eq!(list[0].command(), "pct enter 100");
        let found = GuestInfo::find(&resources, 101).unwrap();
        assert_eq!(found.node, "pve1");
        assert_eq!(found.container(), list[1]);
        assert_eq!(GuestInfo::find(&resources, 999), None);
    }

    fn wait(server: &str, vmid: u32) -> StartWait {
        StartWait {
            server: server.into(),
            node: "pve1".into(),
            container: Container {
                vmid,
                status: "stopped".into(),
                name: "web".into(),
            },
            upid: None,
        }
    }

    fn upid(vmid: u32, n: u32) -> Upid {
        Upid(format!(
            "UPID:pve1:0000{n:04X}:00000000:00000000:vzstart:{vmid}:root@pam:"
        ))
    }

    #[test]
    fn start_and_enter_waits_for_an_ok_start() {
        let mut waits = vec![wait("s1", 101), wait("s2", 101), wait("s1", 102)];
        // Another guest's task, or another server's: nothing.
        assert_eq!(
            start_finished(&mut waits, "s1", None, Some(103), &TaskOutcome::Ok),
            None
        );
        assert_eq!(
            start_finished(&mut waits, "s3", None, Some(101), &TaskOutcome::Ok),
            None
        );
        assert_eq!(waits.len(), 3);
        assert_eq!(
            start_finished(&mut waits, "s1", None, Some(101), &TaskOutcome::Ok),
            Some(wait("s1", 101))
        );
        assert_eq!(waits.len(), 2);
        assert_eq!(
            start_finished(
                &mut waits,
                "s1",
                None,
                Some(102),
                &TaskOutcome::Warnings("WARNINGS: 1".into())
            ),
            Some(wait("s1", 102)),
            "warnings still started it"
        );
        // A failed start drops the wait without entering.
        assert_eq!(
            start_finished(
                &mut waits,
                "s2",
                None,
                Some(101),
                &TaskOutcome::Failed("boom".into())
            ),
            None
        );
        assert!(waits.is_empty());
        let mut waits = vec![wait("s1", 101)];
        assert_eq!(
            start_finished(&mut waits, "s1", None, Some(101), &TaskOutcome::Unknown),
            None
        );
        assert!(waits.is_empty(), "unknown: given up");
        let mut waits = vec![wait("s1", 101)];
        assert_eq!(
            start_finished(&mut waits, "s1", None, None, &TaskOutcome::Ok),
            None
        );
        assert_eq!(waits.len(), 1, "a task for no guest");
    }

    /// Deferred minor (b): once its call answered, a wait follows its own
    /// task's UPID, so only that task's end settles it.
    #[test]
    fn start_wait_follows_its_task_once_known() {
        let mut waits = vec![wait("s1", 101), wait("s2", 101)];
        start_begun(&mut waits, "s1", 101, &upid(101, 1));
        assert_eq!(waits[0].upid, Some(upid(101, 1)));
        assert_eq!(waits[1].upid, None, "another server's wait is untouched");
        // A second answer never re-keys a wait that has its task.
        start_begun(&mut waits, "s1", 101, &upid(101, 2));
        assert_eq!(waits[0].upid, Some(upid(101, 1)));

        // Another task for the same guest: not this wait's.
        assert_eq!(
            start_finished(
                &mut waits,
                "s1",
                Some(&upid(101, 2)),
                Some(101),
                &TaskOutcome::Ok
            ),
            None
        );
        assert_eq!(waits.len(), 2);
        let entered = start_finished(
            &mut waits,
            "s1",
            Some(&upid(101, 1)),
            Some(101),
            &TaskOutcome::Ok,
        )
        .unwrap();
        assert_eq!(entered.container.vmid, 101);
        assert_eq!(entered.server, "s1");
        assert_eq!(waits, vec![wait("s2", 101)]);

        // An end with a UPID never settles a wait by its vmid.
        let mut waits = vec![wait("s1", 101)];
        assert_eq!(
            start_finished(
                &mut waits,
                "s1",
                Some(&upid(101, 3)),
                Some(101),
                &TaskOutcome::Ok
            ),
            None
        );
        assert_eq!(waits.len(), 1);
    }

    /// Deferred minor (b): a removed server's waits, or one edited to
    /// another endpoint, are dropped.
    #[test]
    fn forget_waits_drops_only_that_servers() {
        let mut waits = vec![wait("s1", 101), wait("s2", 101), wait("s1", 102)];
        forget_waits(&mut waits, "s1");
        assert_eq!(waits, vec![wait("s2", 101)]);
        forget_waits(&mut waits, "nope");
        assert_eq!(waits.len(), 1);
    }

    /// Deferred minor (c).
    #[test]
    fn queued_containers_drop_when_the_connect_ends() {
        let disconnected = NodeState::Disconnected { reason: "x".into() };
        assert_eq!(queued_step(&NodeState::Attached, false), QueueStep::Open);
        assert_eq!(
            queued_step(&NodeState::Plain { hint: "h".into() }, false),
            QueueStep::Blocked
        );
        assert_eq!(queued_step(&disconnected, false), QueueStep::Drop);
        assert_eq!(
            queued_step(&NodeState::Ended { reason: None }, false),
            QueueStep::Drop
        );
        assert_eq!(
            queued_step(&disconnected, true),
            QueueStep::Keep,
            "stopped at a host key with its prompt showing: kept"
        );
        assert_eq!(queued_step(&NodeState::Connecting, false), QueueStep::Keep);
        assert_eq!(
            queued_step(&NodeState::Waiting { reason: "w".into() }, false),
            QueueStep::Keep
        );
    }

    /// A restored node stops at its host key: no prompt comes (it shows
    /// its status tab), so its queue goes.
    #[test]
    fn restored_node_at_a_host_key_drops_its_queue() {
        let disconnected = NodeState::Disconnected {
            reason: "unknown host key".into(),
        };
        assert_eq!(queued_step(&disconnected, false), QueueStep::Drop);
    }

    /// Cancelling the host key prompt drops the queue of the node it was
    /// for, and only that one.
    #[test]
    fn cancelled_prompt_drops_that_nodes_queue() {
        let nodes = [
            ("10.0.0.2", true),
            ("10.0.0.2", false),
            ("10.0.0.3", true),
            ("PVE2.lan ", true),
        ];
        assert_eq!(
            prompt_cancelled("10.0.0.2", nodes),
            vec![true, false, false, false]
        );
        assert_eq!(
            prompt_cancelled("pve2.lan", nodes),
            vec![false, false, false, true]
        );
    }

    #[test]
    fn remove_server_converts_open_tree_nodes_to_ssh() {
        let waiting = NodeState::Waiting {
            reason: waiting_text("Lab"),
        };
        let attached = NodeState::Attached;
        let disconnected = NodeState::Disconnected { reason: "x".into() };
        let origins = [
            tree("s1", "pve1"),
            tree("s1", "pve2"),
            ssh("pve1"),
            tree("s2", "pve1"),
            tree("s1", "pve3"),
            tree("s1", "pve4"),
        ];
        let nodes = [
            (&origins[0], &attached, "100.64.0.1"),
            (&origins[1], &waiting, ""),
            (&origins[2], &attached, "pve1"),
            (&origins[3], &attached, "10.0.0.9"),
            (&origins[4], &disconnected, "10.0.0.3"),
            (&origins[5], &NodeState::Connecting, "pve4.lan"),
        ];
        assert_eq!(
            removal_plan(nodes, "s1"),
            vec![
                Removal::Ssh("100.64.0.1".into()),
                Removal::Close,
                Removal::Keep,
                Removal::Keep,
                Removal::Ssh("10.0.0.3".into()),
                Removal::Ssh("pve4.lan".into()),
            ]
        );
        assert_eq!(removal_plan(nodes, "s3"), vec![Removal::Keep; 6]);
    }

    /// Deferred minor (a): restore checks tree nodes against the servers
    /// of the same settings file the entries were read from.
    #[test]
    fn restore_list_checks_the_same_snapshot() {
        let mut saved = Settings::default();
        saved.upsert_server(config());
        saved.open_nodes = vec![
            OpenNode::Ssh("pve1".into()),
            OpenNode::Tree {
                server: "s1".into(),
                node: "pve1".into(),
            },
            OpenNode::Tree {
                server: "gone".into(),
                node: "pve9".into(),
            },
            OpenNode::Ssh("PVE1 ".into()),
        ];
        assert_eq!(
            restore_list(&saved),
            vec![
                Restored::Node(ssh("pve1")),
                Restored::Node(tree("s1", "pve1"))
            ],
            "the removed server's node and the repeated host are dropped"
        );
        saved.servers.clear();
        assert_eq!(restore_list(&saved), vec![Restored::Node(ssh("pve1"))]);
    }

    /// Deferred minor (f): the tree's containers are read straight from
    /// each resource.
    #[test]
    fn guest_info_of_a_resource() {
        let r = lxc(100, "pve1", "running", false);
        let g = GuestInfo::of(&r).unwrap();
        assert_eq!(
            (g.kind, g.vmid, g.node, g.name, g.status, g.template),
            (GuestKind::Lxc, 100, "pve1", Some("ct100"), "running", false)
        );
        assert_eq!(GuestInfo::of(&Resource::Other), None);
    }

    #[test]
    fn host_keys_compare_trimmed_and_lowercased() {
        assert_eq!(host_key(" PVE1 "), "pve1");
        assert_eq!(crate::workspace::host_key("Pve2"), "pve2", "re-exported");
    }
}
