//! Opening shells from the resource tree, pure: which SSH address a node is
//! reached at ([`ssh_address`]), what a node session is ([`NodeOrigin`]),
//! what Enter on a row does ([`primary_action`]), when a restored node that
//! waits for its server opens ([`wait_step`]), which saved nodes come back
//! ([`restorable`]) and when "Start and enter" enters ([`start_finished`]).

use proxmox_api::{ClusterNode, GuestKind, Resource};

use crate::container_picker::Container;
use crate::node::NodeState;
use crate::servers::TaskOutcome;
use crate::settings::{OpenNode, ServerConfig};
use crate::tree::RowKey;
use crate::workspace::host_key;

/// The SSH address for `node` of a server: the override, else the server's
/// own host for the node it is (`local`), else the node's cluster IP.
pub fn ssh_address(config: &ServerConfig, nodes: &[ClusterNode], node: &str) -> Option<String> {
    if let Some(host) = config.node_overrides.get(node) {
        return Some(host.clone());
    }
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
}

impl NodeOrigin {
    /// The tab label: the Proxmox node name, or the host as typed.
    pub fn label(&self) -> &str {
        match self {
            NodeOrigin::Ssh { host } => host,
            NodeOrigin::Tree { node, .. } => node,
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
            _ => false,
        }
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
        }
    }

    pub fn from_open_node(entry: &OpenNode) -> NodeOrigin {
        match entry {
            OpenNode::Ssh(host) => NodeOrigin::Ssh { host: host.clone() },
            OpenNode::Tree { server, node } => NodeOrigin::Tree {
                server: server.clone(),
                node: node.clone(),
            },
        }
    }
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
    /// Guest `vmid` among `resources`.
    pub fn find(resources: &'a [Resource], vmid: u32) -> Option<GuestInfo<'a>> {
        resources.iter().find_map(|r| match r {
            Resource::Guest {
                kind,
                vmid: v,
                node,
                name,
                status,
                template,
            } if *v == vmid => Some(GuestInfo {
                kind: *kind,
                vmid,
                node,
                name: name.as_deref(),
                status,
                template: *template,
            }),
            _ => None,
        })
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
    /// A new tmux window running `pct enter` on the container's node.
    Enter {
        server: String,
        node: String,
        container: Container,
    },
    /// The row's action menu (a VM, a template, a container that isn't
    /// running: its menu has "Start and enter" first when stopped).
    Menu,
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
        (RowKey::Guest { server, .. }, Some(g))
            if g.kind == GuestKind::Lxc && !g.template && g.status == "running" =>
        {
            Primary::Enter {
                server: server.clone(),
                node: g.node.to_owned(),
                container: g.container(),
            }
        }
        (RowKey::Guest { .. }, Some(_)) => Primary::Menu,
        _ => Primary::Nothing,
    }
}

/// The saved open nodes that come back: tree nodes of a server that was
/// removed are dropped.
pub fn restorable(saved: &[OpenNode], server_exists: impl Fn(&str) -> bool) -> Vec<NodeOrigin> {
    saved
        .iter()
        .filter(|entry| match entry {
            OpenNode::Ssh(_) => true,
            OpenNode::Tree { server, .. } => server_exists(server),
        })
        .map(NodeOrigin::from_open_node)
        .collect()
}

/// The open nodes to save, in tab order.
pub fn open_nodes<'a>(origins: impl IntoIterator<Item = &'a NodeOrigin>) -> Vec<OpenNode> {
    origins.into_iter().map(NodeOrigin::open_node).collect()
}

/// The running-or-not LXC containers of `node`, as the tree lists them
/// (templates left out): the container picker's list for a tree node.
pub fn tree_containers(resources: &[Resource], node: &str) -> Vec<Container> {
    resources
        .iter()
        .filter_map(|r| match r {
            Resource::Guest {
                kind: GuestKind::Lxc,
                vmid,
                template: false,
                ..
            } => GuestInfo::find(resources, *vmid).filter(|g| g.node == node),
            _ => None,
        })
        .map(|g| g.container())
        .collect()
}

/// A container to enter once its Start task ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartWait {
    pub server: String,
    pub node: String,
    pub container: Container,
}

/// A Start task for guest `vmid` of `server` ended (or its call failed,
/// `outcome` then [`TaskOutcome::Failed`]): its wait is dropped, and
/// returned if the task ended OK (with or without warnings), to enter.
pub fn start_finished(
    waits: &mut Vec<StartWait>,
    server: &str,
    vmid: Option<u32>,
    outcome: &TaskOutcome,
) -> Option<StartWait> {
    let vmid = vmid?;
    let i = waits
        .iter()
        .position(|w| w.server == server && w.container.vmid == vmid)?;
    let wait = waits.remove(i);
    matches!(outcome, TaskOutcome::Ok | TaskOutcome::Warnings(_)).then_some(wait)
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
            assert_eq!(NodeOrigin::from_open_node(&origin.open_node()), origin);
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

    #[test]
    fn container_primary_action() {
        let key = RowKey::Guest {
            server: "s1".into(),
            vmid: 101,
        };
        let primary = |g| primary_action(&key, Some(g));
        assert_eq!(
            primary(guest(GuestKind::Lxc, "running", false)),
            Primary::Enter {
                server: "s1".into(),
                node: "pve2".into(),
                container: Container {
                    vmid: 101,
                    status: "running".into(),
                    name: "web".into()
                }
            }
        );
        assert_eq!(
            primary(guest(GuestKind::Lxc, "stopped", false)),
            Primary::Menu
        );
        assert_eq!(
            primary(guest(GuestKind::Lxc, "paused", false)),
            Primary::Menu
        );
        assert_eq!(
            primary(guest(GuestKind::Lxc, "running", true)),
            Primary::Menu
        );
        assert_eq!(
            primary(guest(GuestKind::Qemu, "running", false)),
            Primary::Menu
        );
        assert_eq!(
            primary(guest(GuestKind::Qemu, "stopped", true)),
            Primary::Menu
        );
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
        let saved = open_nodes(&origins);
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
        assert_eq!(restored, vec![ssh("pve1"), tree("s1", "pve1"), ssh("pve2")]);
        // Saving what was restored keeps the tree entry.
        assert_eq!(open_nodes(&restored)[1], tree("s1", "pve1").open_node());
    }

    fn lxc(vmid: u32, node: &str, status: &str, template: bool) -> Resource {
        Resource::Guest {
            kind: GuestKind::Lxc,
            vmid,
            node: node.into(),
            name: Some(format!("ct{vmid}")),
            status: status.into(),
            template,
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

    #[test]
    fn start_and_enter_waits_for_an_ok_start() {
        let wait = |server: &str, vmid| StartWait {
            server: server.into(),
            node: "pve1".into(),
            container: Container {
                vmid,
                status: "stopped".into(),
                name: "web".into(),
            },
        };
        let mut waits = vec![wait("s1", 101), wait("s2", 101), wait("s1", 102)];
        // Another guest's task, or another server's: nothing.
        assert_eq!(
            start_finished(&mut waits, "s1", Some(103), &TaskOutcome::Ok),
            None
        );
        assert_eq!(
            start_finished(&mut waits, "s3", Some(101), &TaskOutcome::Ok),
            None
        );
        assert_eq!(waits.len(), 3);
        assert_eq!(
            start_finished(&mut waits, "s1", Some(101), &TaskOutcome::Ok),
            Some(wait("s1", 101))
        );
        assert_eq!(waits.len(), 2);
        assert_eq!(
            start_finished(
                &mut waits,
                "s1",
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
                Some(101),
                &TaskOutcome::Failed("boom".into())
            ),
            None
        );
        assert!(waits.is_empty());
        let mut waits = vec![wait("s1", 101)];
        assert_eq!(
            start_finished(&mut waits, "s1", Some(101), &TaskOutcome::Unknown),
            None
        );
        assert!(waits.is_empty(), "unknown: given up");
        let mut waits = vec![wait("s1", 101)];
        assert_eq!(
            start_finished(&mut waits, "s1", None, &TaskOutcome::Ok),
            None
        );
        assert_eq!(waits.len(), 1, "a task for no guest");
    }
}
