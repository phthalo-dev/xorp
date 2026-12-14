use super::*;

/// A guest's detail tab.
pub(super) struct DetailEntry {
    pub(super) server: String,
    pub(super) vmid: u32,
    pub(super) data: Entity<DetailData>,
    pub(super) view: Entity<GuestDetail>,
    /// Its dot and staleness dim the tab: re-render on its changes.
    pub(super) _observe: Subscription,
    /// Its SSH, "Log in as…" and "Set SSH address…".
    pub(super) _events: Subscription,
}

impl DetailEntry {
    pub(super) fn key(&self) -> TabKey {
        TabKey::Detail {
            server: self.server.clone(),
            vmid: self.vmid,
        }
    }

    pub(super) fn is(&self, server: &str, vmid: u32) -> bool {
        self.server == server && self.vmid == vmid
    }
}

/// A node's detail tab.
pub(super) struct NodeDetailEntry {
    pub(super) server: String,
    pub(super) node: String,
    pub(super) data: Entity<NodeData>,
    pub(super) view: Entity<NodeDetail>,
    /// Its staleness and goneness dim the tab: re-render on its changes.
    pub(super) _observe: Subscription,
    /// A guest clicked in a who list.
    pub(super) _events: Subscription,
}

impl NodeDetailEntry {
    pub(super) fn key(&self) -> TabKey {
        TabKey::NodeDetail {
            server: self.server.clone(),
            name: self.node.clone(),
        }
    }

    pub(super) fn is(&self, server: &str, node: &str) -> bool {
        self.server == server && self.node == node
    }
}

impl Workspace {
    /// Opens guest `vmid`'s detail tab, or focuses it if it is open.
    pub fn open_detail(
        &mut self,
        server: &str,
        vmid: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = TabKey::Detail {
            server: server.to_owned(),
            vmid,
        };
        if !self.details.iter().any(|d| d.is(server, vmid)) {
            if self.servers.read(cx).state(server).is_none() {
                self.show_window_notice("That server was removed.".to_owned(), cx);
                return;
            }
            self.push_detail(server.to_owned(), vmid, window, cx);
            self.rebuild(Some, window, cx);
            self.save_open_nodes(cx);
        }
        self.activate(key, window, cx);
        self.focus_active(true, window, cx);
    }

    // ---- node detail tabs ----

    /// Opens node `node`'s detail tab, or focuses it if it is open.
    pub fn open_node_detail(
        &mut self,
        server: &str,
        node: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = TabKey::NodeDetail {
            server: server.to_owned(),
            name: node.to_owned(),
        };
        if !self.node_details.iter().any(|d| d.is(server, node)) {
            if self.servers.read(cx).state(server).is_none() {
                self.show_window_notice("That server was removed.".to_owned(), cx);
                return;
            }
            self.push_node_detail(server.to_owned(), node.to_owned(), window, cx);
            self.rebuild(Some, window, cx);
            self.save_open_nodes(cx);
        }
        self.activate(key, window, cx);
        self.focus_active(true, window, cx);
    }

    /// Adds node `node`'s tab (hidden: the visibility sync shows it). Tabs
    /// are not rebuilt.
    pub(super) fn push_node_detail(
        &mut self,
        server: String,
        node: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let servers = self.servers.clone();
        let data = cx.new(|cx| NodeData::new(servers.clone(), server.clone(), node.clone(), cx));
        let view = cx.new(|cx| NodeDetail::new(servers, data.clone(), cx));
        let observe = cx.observe(&data, |_, _, cx| cx.notify());
        let events = cx.subscribe_in(&view, window, Self::on_node_detail_event);
        self.node_details.push(NodeDetailEntry {
            server,
            node,
            data,
            view,
            _observe: observe,
            _events: events,
        });
        self.slots.push(Slot::NodeDetail);
    }

    pub(super) fn on_node_detail_event(
        &mut self,
        view: &Entity<NodeDetail>,
        event: &NodeDetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self
            .node_details
            .iter()
            .find(|d| d.view == *view)
            .map(|d| d.server.clone())
        else {
            return;
        };
        match event {
            NodeDetailEvent::OpenGuest { vmid } => self.open_detail(&server, *vmid, window, cx),
        }
    }

    /// Closes node tab `index` (of `node_details`); a neighbour takes
    /// focus.
    pub(super) fn close_node_detail(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.node_details.len() {
            return;
        }
        let entry = self.node_details.remove(index);
        entry.data.update(cx, |d, cx| d.set_visible(false, cx));
        if let Some(at) = slot_position(&self.slots, Slot::NodeDetail, index) {
            self.slots.remove(at);
        }
        let closed = entry.key();
        self.rebuild(|k| (k != closed).then_some(k), window, cx);
        self.save_open_nodes(cx);
        self.after_last_tab(window, cx);
    }

    /// The node tab `key` stands for, if it is one.
    pub(super) fn node_detail(&self, key: &TabKey) -> Option<&NodeDetailEntry> {
        let TabKey::NodeDetail { server, name } = key else {
            return None;
        };
        self.node_details.iter().find(|d| d.is(server, name))
    }

    // ---- guest sessions ----

    /// A guest detail tab's request.
    pub(super) fn on_detail_event(
        &mut self,
        view: &Entity<GuestDetail>,
        event: &GuestDetailEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((server, vmid)) = self
            .details
            .iter()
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

    /// Adds guest `vmid`'s detail tab after the others, hidden. Its kind
    /// and node come from the server's resources if known; otherwise its
    /// data reads them once they arrive. Tabs are not rebuilt.
    pub(super) fn push_detail(
        &mut self,
        server: String,
        vmid: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        // Its addresses may be what a waiting guest session waits for.
        let id = server.clone();
        let observe = cx.observe_in(&data, window, move |ws, _, window, cx| {
            ws.resolve_waiting_guests(Some(&id), window, cx);
            cx.notify();
        });
        let events = cx.subscribe_in(&view, window, Self::on_detail_event);
        self.details.push(DetailEntry {
            server,
            vmid,
            data,
            view,
            _observe: observe,
            _events: events,
        });
        self.slots.push(Slot::Detail);
    }

    /// Closes detail tab `index` (of `details`); a neighbour takes focus.
    pub(super) fn close_detail(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.details.len() {
            return;
        }
        let entry = self.details.remove(index);
        entry.data.update(cx, |d, cx| d.set_visible(false, cx));
        if let Some(at) = slot_position(&self.slots, Slot::Detail, index) {
            self.slots.remove(at);
        }
        let closed = entry.key();
        self.rebuild(|k| (k != closed).then_some(k), window, cx);
        self.save_open_nodes(cx);
        self.after_last_tab(window, cx);
    }

    /// Shows the centre's active detail or node tab's data (polling) and hides
    /// every other one's; none while the window is hidden.
    pub(super) fn sync_detail_visibility(&mut self, cx: &mut Context<Self>) {
        let active = self.centre_key();
        for entry in &self.details {
            let visible = self.window_visible && active.as_ref() == Some(&entry.key());
            entry.data.update(cx, |d, cx| d.set_visible(visible, cx));
        }
        for entry in &self.node_details {
            let visible = self.window_visible && active.as_ref() == Some(&entry.key());
            entry.data.update(cx, |d, cx| d.set_visible(visible, cx));
        }
    }

    /// The detail tab `key` stands for, if it is one.
    pub(super) fn detail(&self, key: &TabKey) -> Option<&DetailEntry> {
        let TabKey::Detail { server, vmid } = key else {
            return None;
        };
        self.details.iter().find(|d| d.is(server, *vmid))
    }
}
