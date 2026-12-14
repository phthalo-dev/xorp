//! The guest, node, storage pool and server overviews' entities: the M4
//! guest detail, the M5 node page (also, in pool mode, a storage pool's
//! page) and the M7 cluster health page, made when their row is first
//! selected and cached in [`super::overview::Overviews`].

use super::*;

/// A guest's overview: the M4 detail view.
pub(super) struct DetailEntry {
    pub(super) server: String,
    pub(super) vmid: u32,
    pub(super) data: Entity<DetailData>,
    pub(super) view: Entity<GuestDetail>,
    /// Its addresses may be what a waiting guest session waits for.
    pub(super) _observe: Subscription,
    /// Its SSH, "Log in as…" and "Set SSH address…".
    pub(super) _events: Subscription,
}

/// A node's overview, the M5 node page, or a storage pool's: that page in
/// pool mode.
pub(super) struct NodeDetailEntry {
    pub(super) server: String,
    pub(super) data: Entity<NodeData>,
    pub(super) view: Entity<NodeDetail>,
    /// A guest clicked in a who list.
    pub(super) _events: Subscription,
}

/// A server's overview: its cluster health.
pub(super) struct ServerHealthEntry {
    pub(super) server: String,
    pub(super) data: Entity<HealthData>,
    pub(super) view: Entity<ServerHealth>,
    /// A problem or node row clicked.
    pub(super) _events: Subscription,
}

/// A node's storage folder page: its pools.
pub(super) struct StorageGroupEntry {
    pub(super) server: String,
    pub(super) view: Entity<StorageGroup>,
    /// A pool row clicked.
    pub(super) _events: Subscription,
}

impl Workspace {
    /// Guest `vmid`'s overview, hidden (the visibility sync shows it). Its
    /// kind and node come from the server's resources if known; otherwise
    /// its data reads them once they arrive.
    pub(super) fn new_guest_overview(
        &mut self,
        server: String,
        vmid: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DetailEntry {
        let (kind, node) = self
            .servers
            .read(cx)
            .state(&server)
            .and_then(|s| GuestInfo::find(&s.resources, vmid))
            .map(|g| (g.kind, g.node.to_owned()))
            .unwrap_or((proxmox_api::GuestKind::Qemu, String::new()));
        let servers = self.servers.clone();
        let data =
            cx.new(|cx| DetailData::new(servers.clone(), server.clone(), vmid, kind, node, cx));
        let view = cx.new(|cx| GuestDetail::new(servers, data.clone(), cx));
        let id = server.clone();
        let observe = cx.observe_in(&data, window, move |ws, _, window, cx| {
            ws.resolve_waiting_guests(Some(&id), window, cx);
        });
        let events = cx.subscribe_in(&view, window, Self::on_detail_event);
        DetailEntry {
            server,
            vmid,
            data,
            view,
            _observe: observe,
            _events: events,
        }
    }

    /// Node `node`'s overview, hidden (the visibility sync shows it).
    pub(super) fn new_node_overview(
        &mut self,
        server: String,
        node: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> NodeDetailEntry {
        let servers = self.servers.clone();
        let data = cx.new(|cx| NodeData::new(servers, server.clone(), node, cx));
        self.node_page(server, data, window, cx)
    }

    /// Storage pool `storage` on node `node`'s page, hidden (the visibility
    /// sync shows it).
    pub(super) fn new_storage_overview(
        &mut self,
        server: String,
        node: String,
        storage: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> NodeDetailEntry {
        let servers = self.servers.clone();
        let data = cx.new(|cx| NodeData::new_pool(servers, server.clone(), node, storage, cx));
        self.node_page(server, data, window, cx)
    }

    /// The node page drawing `data`, its who-list clicks handled.
    fn node_page(
        &mut self,
        server: String,
        data: Entity<NodeData>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> NodeDetailEntry {
        let servers = self.servers.clone();
        let view = cx.new(|cx| NodeDetail::new(servers, data.clone(), cx));
        let events = cx.subscribe_in(&view, window, Self::on_node_detail_event);
        NodeDetailEntry {
            server,
            data,
            view,
            _events: events,
        }
    }

    /// Server `server`'s health page, hidden (the visibility sync shows it).
    pub(super) fn new_server_overview(
        &mut self,
        server: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ServerHealthEntry {
        let servers = self.servers.clone();
        let data = cx.new(|cx| HealthData::new(servers.clone(), server.clone(), cx));
        let view = cx.new(|cx| ServerHealth::new(servers, data.clone(), cx));
        let events = cx.subscribe_in(&view, window, Self::on_server_health_event);
        ServerHealthEntry {
            server,
            data,
            view,
            _events: events,
        }
    }

    /// Node `node`'s storage folder page.
    pub(super) fn new_storage_group_overview(
        &mut self,
        server: String,
        node: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> StorageGroupEntry {
        let servers = self.servers.clone();
        let view = cx.new(|cx| StorageGroup::new(servers, server.clone(), node, cx));
        let events = cx.subscribe_in(&view, window, Self::on_storage_group_event);
        StorageGroupEntry {
            server,
            view,
            _events: events,
        }
    }

    /// A pool row clicked on a storage folder page: its row is selected, if
    /// it exists; otherwise nothing.
    pub(super) fn on_storage_group_event(
        &mut self,
        view: &Entity<StorageGroup>,
        event: &StorageGroupEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self
            .overviews
            .groups()
            .find(|d| d.view == *view)
            .map(|d| d.server.clone())
        else {
            return;
        };
        match event {
            StorageGroupEvent::Open(key) if key.server() == server => {
                self.select_existing(key.clone(), window, cx)
            }
            StorageGroupEvent::Open(_) => {}
        }
    }

    /// A problem or node row clicked on a server's health page: its row is
    /// selected (the tree opened to it) and its overview shown; nothing if
    /// the row doesn't exist.
    pub(super) fn on_server_health_event(
        &mut self,
        view: &Entity<ServerHealth>,
        event: &ServerHealthEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self
            .overviews
            .servers()
            .find(|d| d.view == *view)
            .map(|d| d.server.clone())
        else {
            return;
        };
        match event {
            ServerHealthEvent::Open(key) if key.server() == server => {
                self.select_existing(key.clone(), window, cx)
            }
            ServerHealthEvent::Open(_) => {}
        }
    }

    /// A guest clicked in a node's or a pool's who list: its row is
    /// selected (its node opened in the tree) and its overview shown.
    pub(super) fn on_node_detail_event(
        &mut self,
        view: &Entity<NodeDetail>,
        event: &NodeDetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self
            .overviews
            .nodes()
            .find(|d| d.view == *view)
            .map(|d| d.server.clone())
        else {
            return;
        };
        match event {
            NodeDetailEvent::OpenGuest { vmid } => {
                let key = RowKey::Guest {
                    server,
                    vmid: *vmid,
                };
                self.select_who_guest(key, window, cx);
            }
        }
    }

    /// A guest overview's request.
    pub(super) fn on_detail_event(
        &mut self,
        view: &Entity<GuestDetail>,
        event: &GuestDetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((server, vmid)) = self
            .overviews
            .guests()
            .find(|d| d.view == *view)
            .map(|d| (d.server.clone(), d.vmid))
        else {
            return;
        };
        match event {
            GuestDetailEvent::Ssh(clicked) => {
                match self.detail_ssh_refusal(&server, vmid, *clicked, cx) {
                    Some(why) => self.show_window_notice(why, cx),
                    None => self.ssh_to_guest(&server, vmid, *clicked, window, cx),
                }
            }
            GuestDetailEvent::LoginAs => self.open_guest_form(&server, vmid, true, window, cx),
            GuestDetailEvent::SetAddress => self.open_guest_form(&server, vmid, false, window, cx),
            GuestDetailEvent::PctEnter => self.pct_enter(&server, vmid, window, cx),
        }
    }
}
