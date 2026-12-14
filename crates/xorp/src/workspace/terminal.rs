use super::*;

pub(super) struct NodeEntry {
    pub(super) node: Entity<NodeSession>,
    /// Containers to enter (a tmux window each) once the node is attached.
    pub(super) queued: Vec<Container>,
    /// Opened by the user, not restored: if its first connect stops at the
    /// host key, the connect overlay prompts for it at once.
    pub(super) prompt_trust: bool,
    /// The focused pane of each window, once one was chosen.
    pub(super) focused: HashMap<WindowId, PaneId>,
    /// Every pane's window and rect as last seen, kept past its removal
    /// from the layout until `PaneClosed`, so focus can fall back to the
    /// pane nearest the closed one.
    pub(super) rects: HashMap<PaneId, (WindowId, Rect)>,
    /// False once the session ended, until the next attach: the old windows
    /// are dead, so the node shows its status tab instead.
    pub(super) show_windows: bool,
    /// tmux's message for a command that failed, shown over the node's tabs
    /// until `_notice_timer` clears it.
    pub(super) notice: Option<String>,
    pub(super) _notice_timer: Option<Task<()>>,
    pub(super) _events: Subscription,
    pub(super) _observe: Subscription,
    pub(super) _plain_events: Option<Subscription>,
}

/// A divider drag in progress: sizes come from the total pointer travel
/// since the press, applied to the divider as tmux last laid it out then.
pub(super) struct DividerDrag {
    pub(super) node: usize,
    pub(super) divider: Divider,
    pub(super) start: Point<Pixels>,
    pub(super) cell: CellMetrics,
    pub(super) throttle: ResizeThrottle,
    /// Sends the size the throttle held back once a paused drag's interval
    /// is up; dropped (cancelled) on the next send or on release.
    pub(super) trailing: Option<Task<()>>,
}

pub(super) fn resize_cursor(divider: &Divider) -> CursorStyle {
    if divider.vertical {
        CursorStyle::ResizeLeftRight
    } else {
        CursorStyle::ResizeUpDown
    }
}

/// The open container picker and the node it lists.
pub(super) struct PickerState {
    pub(super) view: Entity<ContainerPicker>,
    pub(super) node: usize,
    pub(super) _events: Subscription,
}

impl Workspace {
    /// The host key prompt for `host` was cancelled: the containers queued
    /// on the node it was for won't open.
    pub(super) fn drop_queues_for(&mut self, host: &str, cx: &mut Context<Self>) {
        let drop = prompt_cancelled(
            host,
            self.nodes.iter().map(|e| {
                let n = e.node.read(cx);
                (n.host.as_str(), n.needs_trust())
            }),
        );
        for (entry, drop) in self.nodes.iter_mut().zip(drop) {
            if drop {
                entry.queued.clear();
            }
        }
    }

    // ---- nodes ----

    pub(super) fn add_node(
        &mut self,
        host: String,
        spec: HostSpec,
        connection: SshConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = host_key(&host);
        // A node waiting on its host key (an SSH node, or a tree node at
        // this address), which the connect view just confirmed: it takes
        // this connection.
        if let Some(index) = self.nodes.iter().position(|e| {
            let node = e.node.read(cx);
            host_key(&node.host) == key && node.needs_trust()
        }) {
            self.nodes[index]
                .node
                .update(cx, |node, cx| node.adopt(spec, connection, window, cx));
            self.overlay = None;
            self.last_target = None;
            self.activate_node(index, window, cx);
            return;
        }
        // Checked before connecting too; this catches a host opened since.
        if self.focus_host(&host, window, cx) {
            return;
        }
        let node = cx.new(|cx| NodeSession::connect(host, spec, connection, window, cx));
        self.push_node(node, false, window, cx);
        let index = self.nodes.len() - 1;
        self.overlay = None;
        self.rebuild(Some, window, cx);
        self.activate_node(index, window, cx);
        self.save_open_nodes(cx);
    }

    /// Adds `node` after the others, following its events. Tabs are not
    /// rebuilt. `prompt_trust`: see [`NodeEntry::prompt_trust`].
    pub(super) fn push_node(
        &mut self,
        node: Entity<NodeSession>,
        prompt_trust: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(size) = self.content_size {
            node.update(cx, |node, _| node.set_client_size(size));
        }
        let events = cx.subscribe_in(&node, window, Self::on_node_event);
        // Panes appear on their first output without an event: follow the
        // node's notify to show and focus them.
        let observe = cx.observe_in(&node, window, |ws, node, window, cx| {
            let active_node = ws.active_key().and_then(|k| k.node());
            if active_node.is_some() && active_node == ws.node_index(&node) {
                ws.focus_active(false, window, cx);
            }
            cx.notify();
        });
        self.slots.push(Slot::Node);
        self.nodes.push(NodeEntry {
            node,
            queued: Vec::new(),
            prompt_trust,
            focused: HashMap::new(),
            rects: HashMap::new(),
            show_windows: true,
            notice: None,
            _notice_timer: None,
            _events: events,
            _observe: observe,
            _plain_events: None,
        });
        self.sync_guest_sessions(cx);
    }

    /// If SSH host `host` is already open: closes the overlay, focuses the
    /// node's first tab and returns `true`. A tree node at that address is
    /// another session, and a node waiting on its host key does not count,
    /// so the connect view goes on to connect (and prompt) for it.
    pub(super) fn focus_host(
        &mut self,
        host: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let origin = NodeOrigin::Ssh {
            host: host.to_owned(),
        };
        let Some(index) = self.nodes.iter().position(|e| {
            let node = e.node.read(cx);
            node.origin.same_session(&origin) && !node.needs_trust()
        }) else {
            return false;
        };
        self.overlay = None;
        self.last_target = None;
        self.activate_node(index, window, cx);
        true
    }

    /// Drops the node (detaching it) and forgets it for the next launch.
    /// With none left and no servers, the full-window add-server form
    /// returns.
    pub(super) fn remove_node(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index >= self.nodes.len() {
            return;
        }
        self.nodes.remove(index);
        if let Some(at) = slot_position(&self.slots, Slot::Node, index) {
            self.slots.remove(at);
        }
        self.sync_guest_sessions(cx);
        self.save_open_nodes(cx);
        self.drag = None;
        // Its node numbers may have shifted.
        self.picker = None;
        self.rebuild(|key| without_node(key, index), window, cx);
        self.after_last_tab(window, cx);
    }

    /// With no tab left: the app's title, and the full-window add-server
    /// form if there is no server either.
    pub(super) fn after_last_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_tabs() {
            window.set_window_title(APP_TITLE);
            if self.overlay.is_none() {
                if self.full_window() {
                    self.overlay = Some(self.add_server_view(window, cx));
                } else {
                    self.focus_active(true, window, cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn node_index(&self, node: &Entity<NodeSession>) -> Option<usize> {
        self.nodes.iter().position(|e| e.node == *node)
    }

    pub(super) fn on_node_event(
        &mut self,
        node: &Entity<NodeSession>,
        event: &NodeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.node_index(node) else {
            return;
        };
        if !matches!(event, NodeEvent::PaneClosed(_)) {
            self.remember_rects(index, cx);
        }
        match event {
            NodeEvent::NewWindow(id, pane) => {
                self.nodes[index].focused.insert(*id, *pane);
                self.rebuild(Some, window, cx);
                self.activate(
                    TabKey::Window {
                        node: index,
                        window: *id,
                    },
                    window,
                    cx,
                );
            }
            NodeEvent::NewPane(pane) => {
                let id = node
                    .read(cx)
                    .windows()
                    .iter()
                    .find(|w| w.layout.panes().iter().any(|(p, _)| p == pane))
                    .map(|w| w.id);
                if let Some(id) = id {
                    self.nodes[index].focused.insert(id, *pane);
                }
                self.rebuild(Some, window, cx);
            }
            NodeEvent::PaneClosed(pane) => {
                self.pane_closed(index, *pane, cx);
                self.rebuild(Some, window, cx);
            }
            NodeEvent::StateChanged => {
                self.on_state_changed(index, window, cx);
                self.rebuild(Some, window, cx);
            }
            NodeEvent::WindowsChanged => {
                let entry = &mut self.nodes[index];
                seed_focus(&mut entry.focused, node.read(cx).windows(), false);
                self.rebuild(Some, window, cx);
            }
            NodeEvent::WindowLayout(_) => {
                self.rebuild(Some, window, cx);
            }
            NodeEvent::Notice(message) => self.show_notice(index, message.clone(), cx),
        }
    }

    /// Shows `message` over the node's tabs for [`NOTICE_DURATION`]; a newer
    /// one replaces it and restarts the clock.
    pub(super) fn show_notice(&mut self, index: usize, message: String, cx: &mut Context<Self>) {
        let entry = &mut self.nodes[index];
        let id = entry.node.entity_id();
        entry.notice = Some(message);
        entry._notice_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_DURATION).await;
            let _ = this.update(cx, |ws, cx| {
                if let Some(entry) = ws.nodes.iter_mut().find(|e| e.node.entity_id() == id) {
                    entry.notice = None;
                    entry._notice_timer = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Records every pane's current rect; a pane missing from the layout
    /// keeps its last one until `PaneClosed`, and a closed window's go.
    pub(super) fn remember_rects(&mut self, index: usize, cx: &App) {
        let entry = &mut self.nodes[index];
        let windows = entry.node.read(cx).windows();
        entry
            .rects
            .retain(|_, (w, _)| windows.iter().any(|x| x.id == *w));
        for w in windows {
            for (pane, rect) in w.layout.panes() {
                entry.rects.insert(pane, (w.id, rect));
            }
        }
    }

    /// If `pane` was its window's focused pane, focus moves to the
    /// remaining pane nearest where it was.
    pub(super) fn pane_closed(&mut self, index: usize, pane: PaneId, cx: &App) {
        let entry = &mut self.nodes[index];
        let last = entry.rects.remove(&pane);
        let node = entry.node.read(cx);
        let mut fallback = None;
        if let Some((window, rect)) = last
            && entry.focused.get(&window) == Some(&pane)
            && let Some(w) = node.windows().iter().find(|w| w.id == window)
        {
            let remaining: Vec<_> = w
                .layout
                .panes()
                .into_iter()
                .filter(|(p, _)| *p != pane && node.pane(*p).is_some())
                .collect();
            fallback = closest_pane(rect, &remaining).map(|p| (window, p));
        }
        entry.focused.retain(|_, p| *p != pane);
        if let Some((window, p)) = fallback {
            entry.focused.insert(window, p);
        }
    }

    pub(super) fn on_state_changed(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The host key prompt can't open over another modal.
        let modal = self.modal_open();
        let node = self.nodes[index].node.read(cx);
        let state = node.state.clone();
        let plain = node.plain_shell();
        let trust_host = node.needs_trust().then(|| node.host.clone());
        let prompt_pending = matches!(state, NodeState::Disconnected { .. })
            && trust_host.is_some()
            && self.nodes[index].prompt_trust
            && !modal;
        let queue_step = queued_step(&state, prompt_pending);
        let entry = &mut self.nodes[index];
        let queued = match queue_step {
            QueueStep::Open | QueueStep::Blocked => std::mem::take(&mut entry.queued),
            // The connect ended: a later reconnect must not open them.
            QueueStep::Drop => {
                entry.queued.clear();
                Vec::new()
            }
            QueueStep::Keep => Vec::new(),
        };
        let prompt = trust_host.filter(|_| prompt_pending);
        if prompt.is_some() || matches!(state, NodeState::Attached | NodeState::Plain { .. }) {
            entry.prompt_trust = false;
        }
        match state {
            NodeState::Ended { .. } => entry.show_windows = false,
            NodeState::Attached => {
                entry.show_windows = true;
                seed_focus(&mut entry.focused, node.windows(), true);
            }
            _ => {}
        }
        if entry._plain_events.is_none()
            && let Some(shell) = plain
        {
            entry._plain_events = Some(cx.subscribe_in(&shell, window, Self::on_plain_event));
        }
        if !queued.is_empty() {
            match queue_step {
                QueueStep::Open => {
                    for container in &queued {
                        self.open_container(index, container, cx);
                    }
                }
                _ => {
                    if let Some(message) = self.picker_blocked(index, cx) {
                        self.show_notice(index, message, cx);
                    }
                }
            }
        }
        if let Some(host) = prompt {
            self.prompt_host_key(&host, window, cx);
        }
    }

    /// A disconnected plain shell asked to go back to connect: drop its node
    /// and open the connect overlay with its host.
    pub(super) fn on_plain_event(
        &mut self,
        shell: &Entity<PlainShell>,
        event: &TerminalEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let TerminalEvent::BackToConnect { host } = event;
        let index = self
            .nodes
            .iter()
            .position(|e| e.node.read(cx).plain_shell().as_ref() == Some(shell));
        if let Some(index) = index {
            self.remove_node(index, window, cx);
        }
        self.open_connect(Some(host), window, cx);
    }

    // ---- tabs ----

    /// The window's focused pane: the chosen one while it exists, else the
    /// first pane in layout order that has an entity.
    pub(super) fn focused_pane(
        &self,
        node: usize,
        window: WindowId,
        cx: &App,
    ) -> Option<(PaneId, Entity<TerminalPane>)> {
        let entry = self.nodes.get(node)?;
        let node = entry.node.read(cx);
        let panes = node
            .windows()
            .iter()
            .find(|w| w.id == window)?
            .layout
            .panes();
        entry
            .focused
            .get(&window)
            .filter(|p| panes.iter().any(|(q, _)| q == *p))
            .and_then(|p| node.pane(*p).map(|e| (*p, e)))
            .or_else(|| {
                panes
                    .iter()
                    .find_map(|(p, _)| node.pane(*p).map(|e| (*p, e)))
            })
    }

    /// Where keyboard focus belongs; `None` while an overlay is open (it
    /// keeps its own). With no tab, the empty content area.
    pub(super) fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        if self.modal_open() {
            return None;
        }
        let Some(key) = self.active_key() else {
            return Some(self.status_focus.clone());
        };
        let handle = match key {
            TabKey::Window { node, window } => self
                .focused_pane(node, window, cx)
                .map(|(_, pane)| pane.focus_handle(cx)),
            TabKey::Plain { node } => self.nodes[node]
                .node
                .read(cx)
                .plain_shell()
                .map(|shell| shell.focus_handle(cx)),
            TabKey::Status { .. } => None,
            TabKey::Detail { .. } => self.detail(&key).map(|d| d.view.focus_handle(cx)),
            TabKey::NodeDetail { .. } => self.node_detail(&key).map(|d| d.view.focus_handle(cx)),
        };
        Some(handle.unwrap_or_else(|| self.status_focus.clone()))
    }

    /// Moves focus to the active tab's target if it changed since last time
    /// (or always, with `force`).
    pub(super) fn focus_active(
        &mut self,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.focus_target(cx) else {
            return;
        };
        if force || self.last_target.as_ref() != Some(&target) {
            window.focus(&target, cx);
            self.last_target = Some(target);
        }
    }

    // ---- sizing ----

    /// The content area's size in cells, from layout. Every node's client
    /// follows it.
    pub(super) fn set_content_size(&mut self, size: TermSize, cx: &mut Context<Self>) {
        if self.content_size == Some(size) {
            return;
        }
        self.content_size = Some(size);
        for entry in &self.nodes {
            entry.node.update(cx, |node, _| node.set_client_size(size));
        }
    }

    // ---- overlay ----

    /// ⌘⇧E: the container picker for the active tab's node. A tmux node
    /// lists its containers (`pct list`, off the UI thread); a plain shell
    /// or a node without a live link says why there is nothing to list.
    pub(super) fn container_shell(
        &mut self,
        _: &ContainerShell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self
            .active_key()
            .and_then(|k| k.node())
            .filter(|_| self.tabs_live())
        else {
            return;
        };
        let session = self.nodes[node].node.read(cx);
        let host = session.label().to_owned();
        let connection = session.connection();
        // A tree node lists the tree's containers; an SSH node asks `pct`.
        let tree = match &session.origin {
            NodeOrigin::Tree { server, node } => Some(
                self.servers
                    .read(cx)
                    .state(server)
                    .map(|s| tree_containers(&s.resources, node))
                    .unwrap_or_default(),
            ),
            NodeOrigin::Ssh { .. } | NodeOrigin::Guest { .. } => None,
        };
        let message = self.picker_blocked(node, cx);
        let view = cx.new(|cx| match (message, tree, connection) {
            (None, Some(containers), _) => ContainerPicker::list(&host, containers, window, cx),
            (None, None, Some(connection)) => ContainerPicker::load(&host, connection, window, cx),
            (message, _, _) => ContainerPicker::message(
                &host,
                message.unwrap_or_else(|| format!("Not connected to {host}")),
                window,
                cx,
            ),
        });
        let events = cx.subscribe_in(&view, window, Self::on_picker_event);
        self.picker = Some(PickerState {
            view,
            node,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    /// Why the node cannot open a container shell now (its state), if so.
    pub(super) fn picker_blocked(&self, node: usize, cx: &App) -> Option<String> {
        let session = self.nodes.get(node)?.node.read(cx);
        let host = &session.host;
        match &session.state {
            NodeState::Attached => None,
            NodeState::Plain { .. } => Some(format!(
                "Container shells need tmux, and {host} is running a plain shell."
            )),
            NodeState::Disconnected { reason } => Some(format!("Disconnected: {reason}")),
            NodeState::Connecting => Some("Reconnecting…".to_owned()),
            NodeState::Waiting { reason } => Some(reason.clone()),
            state @ NodeState::Ended { .. } => state.ended_text(),
        }
    }

    pub(super) fn on_picker_event(
        &mut self,
        _: &Entity<ContainerPicker>,
        event: &PickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let node = self.picker.as_ref().map(|p| p.node);
        // The link may have dropped while the picker was open: stay open
        // and say so rather than sending a command into nothing.
        if let (PickerEvent::Choose(_), Some(node)) = (event, node)
            && let Some(message) = self.picker_blocked(node, cx)
        {
            if let Some(p) = &self.picker {
                p.view
                    .update(cx, |view, cx| view.show_message(message, window, cx));
            }
            return;
        }
        self.close_picker(window, cx);
        if let (PickerEvent::Choose(container), Some(node)) = (event, node) {
            self.open_container(node, &container.clone(), cx);
        }
    }

    /// Closes the picker and puts focus back on the active tab.
    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_active(true, window, cx);
            cx.notify();
        }
    }

    /// A new tmux window running `pct enter`. `NewWindow` then activates
    /// its tab and focuses its pane.
    pub(super) fn open_container(
        &mut self,
        node: usize,
        container: &Container,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.nodes.get(node) {
            entry.node.update(cx, |node, _| {
                node.new_window(Some(&container.window_name()), Some(&container.command()))
            });
        }
    }

    pub(super) fn new_tab(&mut self, _: &NewTab, _: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.active_key().filter(|_| self.tabs_live()) else {
            return;
        };
        if let TabKey::Window { node, .. } | TabKey::Status { node } = key {
            self.nodes[node]
                .node
                .update(cx, |node, _| node.new_window(None, None));
        }
    }

    /// ⌘W: kills the focused pane of a tmux tab; closes (detaches) a plain
    /// or status tab's node, or a tmux tab's node with no live link.
    pub(super) fn close_pane(
        &mut self,
        _: &ClosePane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.active_key().filter(|_| self.tabs_live()) else {
            return;
        };
        match key {
            // No live link (disconnected or ended): close the node instead.
            TabKey::Window { node, .. } if self.nodes[node].node.read(cx).state.can_reconnect() => {
                self.remove_node(node, window, cx)
            }
            TabKey::Window { node, window: id } => {
                if let Some((pane, _)) = self.focused_pane(node, id, cx) {
                    self.nodes[node]
                        .node
                        .update(cx, |node, _| node.kill_pane(pane));
                }
            }
            TabKey::Plain { node } | TabKey::Status { node } => self.remove_node(node, window, cx),
            TabKey::Detail { server, vmid } => {
                if let Some(index) = self.details.iter().position(|d| d.is(&server, vmid)) {
                    self.close_detail(index, window, cx);
                }
            }
            TabKey::NodeDetail { server, name } => {
                if let Some(index) = self.node_details.iter().position(|d| d.is(&server, &name)) {
                    self.close_node_detail(index, window, cx);
                }
            }
        }
    }

    /// The active tab's tmux window and its focused pane, while the
    /// overlay is closed. Without a live link the node sends nothing.
    pub(super) fn active_pane(&self, cx: &App) -> Option<(usize, WindowId, PaneId)> {
        let TabKey::Window { node, window } = self.active_key().filter(|_| self.tabs_live())?
        else {
            return None;
        };
        let (pane, _) = self.focused_pane(node, window, cx)?;
        Some((node, window, pane))
    }

    /// ⌘D (`horizontal`: side by side) and ⌘⇧D: tmux splits the focused
    /// pane; `NewPane` then focuses the new one. Nothing on a plain shell.
    pub(super) fn split(&mut self, horizontal: bool, cx: &mut Context<Self>) {
        if let Some((node, _, pane)) = self.active_pane(cx) {
            self.nodes[node]
                .node
                .update(cx, |node, _| node.split(pane, horizontal));
        }
    }

    /// ⌘⌥arrows: focus the neighboring pane; nothing at the window's edge.
    pub(super) fn focus_dir(
        &mut self,
        dir: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((node, id, pane)) = self.active_pane(cx) else {
            return;
        };
        let next = self.nodes[node]
            .node
            .read(cx)
            .windows()
            .iter()
            .find(|w| w.id == id)
            .and_then(|w| neighbor(&w.layout, pane, dir));
        if let Some(next) = next {
            self.focus_pane(node, id, next, window, cx);
        }
    }

    /// Makes `pane` its window's focused pane, here and in tmux.
    pub(super) fn focus_pane(
        &mut self,
        node: usize,
        id: WindowId,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.nodes.get_mut(node) else {
            return;
        };
        if entry.focused.insert(id, pane) != Some(pane) {
            entry.node.update(cx, |node, _| node.select_pane(pane));
        }
        self.focus_active(false, window, cx);
        cx.notify();
    }

    // ---- divider drags ----

    pub(super) fn start_drag(
        &mut self,
        node: usize,
        divider: Divider,
        start: Point<Pixels>,
        cell: CellMetrics,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = divider.resize else {
            return;
        };
        if self.nodes[node].node.read(cx).state != NodeState::Attached {
            return;
        }
        self.drag = Some(DividerDrag {
            node,
            divider,
            start,
            cell,
            throttle: ResizeThrottle::new(target.current),
            trailing: None,
        });
        cx.notify();
    }

    /// The pointer moved to `at` mid-drag (`released`: the drag is over).
    pub(super) fn drag_to(&mut self, at: Point<Pixels>, released: bool, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        let delta = if drag.divider.vertical {
            at.x - drag.start.x
        } else {
            at.y - drag.start.y
        };
        let Some(cells) = drag_to_cells(&drag.divider, delta, drag.cell) else {
            // Not draggable (`start_drag` refuses these).
            self.drag = None;
            return;
        };
        let now = Instant::now();
        let send = if released {
            drag.throttle.on_release(now, cells)
        } else {
            drag.throttle.on_move(now, cells)
        };
        if send.is_some() {
            drag.trailing = None;
        }
        let due = drag.throttle.pending_due_in(now);
        let (node, divider) = (drag.node, drag.divider);
        if released {
            self.drag = None;
            cx.notify();
        } else if let Some(due) = due
            && drag.trailing.is_none()
        {
            drag.trailing = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(due).await;
                let _ = this.update(cx, |ws, cx| ws.flush_drag(cx));
            }));
        }
        self.send_resize(node, divider, send, cx);
    }

    /// A paused drag's held-back size, once the throttle allows it.
    pub(super) fn flush_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        drag.trailing = None;
        let send = drag.throttle.flush(Instant::now());
        let (node, divider) = (drag.node, drag.divider);
        self.send_resize(node, divider, send, cx);
    }

    pub(super) fn send_resize(
        &self,
        node: usize,
        divider: Divider,
        cells: Option<u16>,
        cx: &mut Context<Self>,
    ) {
        if let (Some(cells), Some(target), Some(entry)) =
            (cells, divider.resize, self.nodes.get(node))
        {
            entry.node.update(cx, |node, _| {
                node.resize_pane(target.pane, divider.vertical, cells)
            });
        }
    }

    pub(super) fn reconnect(&mut self, _: &Reconnect, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(node) = self
            .active_key()
            .filter(|_| self.tabs_live())
            .and_then(|k| k.node())
        {
            self.reconnect_node(node, window, cx);
        }
    }

    /// Reconnects the node; one waiting on its host key goes through the
    /// connect overlay, prefilled, whose prompt confirms the key.
    pub(super) fn reconnect_node(
        &mut self,
        node: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.nodes.get(node) else {
            return;
        };
        let session = entry.node.read(cx);
        if session.needs_trust() {
            let host = session.host.clone();
            self.open_connect(Some(&host), window, cx);
        } else if matches!(session.origin, NodeOrigin::Guest { .. }) {
            // Its addresses again: they may have changed (DHCP), and the
            // user's reconnect may prompt for a host key.
            if session.state.can_reconnect() {
                self.nodes[node].prompt_trust = true;
                self.connect_guest(node, None, true, window, cx);
            }
        } else {
            entry.node.update(cx, |node, cx| node.reconnect(window, cx));
        }
    }

    pub(super) fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_live() {
            let next = step_tab(self.order.len(), self.active.unwrap_or(0), forward);
            self.activate_index(next, window, cx);
        }
    }

    pub(super) fn select(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_live() {
            let i = select_tab(&self.order, n);
            self.activate_index(i, window, cx);
        }
    }

    // ---- rendering ----

    /// A tmux window's body: each pane at its layout rect, a 1px line in
    /// each divider's gap. In a split window the focused pane is outlined
    /// and the others veiled.
    pub(super) fn window_body(
        &self,
        node: usize,
        id: WindowId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let session = self.nodes[node].node.read(cx);
        let Some(layout) = session
            .windows()
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.layout.clone())
        else {
            return div().size_full().into_any_element();
        };
        let cell = cell_metrics(window);
        let origin = point(px(0.), px(0.));
        let focused = self.focused_pane(node, id, cx).map(|(p, _)| p);
        let split = layout.panes().len() > 1;

        let panes: Vec<_> = pane_bounds(&layout, origin, cell)
            .into_iter()
            .filter_map(|(pane, bounds)| {
                let entity = session.pane(pane)?;
                let active = focused == Some(pane);
                let overlay = || div().absolute().top_0().left_0().size_full();
                Some(
                    div()
                        .id(("pane", pane.0 as usize))
                        .absolute()
                        .left(bounds.origin.x)
                        .top(bounds.origin.y)
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        // Capture: the pane takes the press for itself.
                        .capture_any_mouse_down(cx.listener(move |ws, _, window, cx| {
                            ws.focus_pane(node, id, pane, window, cx)
                        }))
                        // Cached: redrawn when the pane notifies (output,
                        // resize, selection), on a focus change or a new
                        // rect; not on the sidebar's or tasks' notifies.
                        .child(entity.cached(StyleRefinement::default().size_full()))
                        .children((split && !active).then(|| {
                            overlay().bg(self.theme.background.opacity(INACTIVE_VEIL_ALPHA))
                        }))
                        .children((split && active).then(|| {
                            overlay()
                                .border_1()
                                .border_color(self.theme.cursor.opacity(FOCUS_BORDER_ALPHA))
                        })),
                )
            })
            .collect();

        let dividers: Vec<_> = layout
            .dividers()
            .into_iter()
            .enumerate()
            .map(|(i, divider)| {
                let gap = cell_bounds(divider_rect(&divider), origin, cell);
                let line = div().absolute().bg(self.theme.selection);
                let line = if divider.vertical {
                    line.top_0()
                        .h_full()
                        .w(px(1.))
                        .left((cell.width - px(1.)) / 2.)
                } else {
                    line.left_0()
                        .w_full()
                        .h(px(1.))
                        .top((cell.height - px(1.)) / 2.)
                };
                div()
                    .id(("divider", i))
                    .absolute()
                    .left(gap.origin.x)
                    .top(gap.origin.y)
                    .w(gap.size.width)
                    .h(gap.size.height)
                    // A divider no single pane can move is drawn, not dragged.
                    .when(divider.resize.is_some(), |d| {
                        d.cursor(resize_cursor(&divider)).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |ws, e: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                ws.start_drag(node, divider, e.position, cell, cx);
                            }),
                        )
                    })
                    .child(line)
            })
            .collect();

        div()
            .relative()
            .size_full()
            .children(panes)
            .children(dividers)
            .into_any_element()
    }

    /// While dragging: follows the pointer anywhere in the window until the
    /// button is released.
    pub(super) fn drag_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let cursor = self.drag.as_ref().map(|d| resize_cursor(&d.divider));
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                // Over panes and off the divider too, until release.
                if let Some(cursor) = cursor {
                    window.set_window_cursor_style(cursor);
                }
                let on_move = this.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let released = e.pressed_button != Some(MouseButton::Left);
                        let _ = on_move.update(cx, |ws, cx| ws.drag_to(e.position, released, cx));
                    }
                });
                let on_up = this.clone();
                window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                        let _ = on_up.update(cx, |ws, cx| ws.drag_to(e.position, true, cx));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    pub(super) fn button(
        &self,
        id: &'static str,
        label: &'static str,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .flex_none()
            .px(px(10.))
            .py(px(3.))
            .rounded(px(4.))
            .bg(self.theme.ansi[4].opacity(0.45))
            .text_color(self.theme.ansi[15])
            .cursor_pointer()
            .child(label)
            // Keep the press from starting a selection underneath.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    /// M1's banner over a disconnected (or reconnecting) node's windows.
    pub(super) fn banner(&self, node: usize, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let session = self.nodes[node].node.read(cx);
        let change_user = session.change_user_offered().then(|| {
            self.button("change-user", CHANGE_USER)
                .on_click(cx.listener(move |ws, _, window, cx| ws.change_user(node, window, cx)))
        });
        let (text, can_reconnect) = match &session.state {
            NodeState::Disconnected { reason } => (format!("Disconnected: {reason}"), true),
            NodeState::Connecting => (session.note().unwrap_or("Reconnecting…").to_owned(), false),
            _ => return None,
        };
        let button = can_reconnect.then(|| {
            self.button("reconnect", "Reconnect ⌘R")
                .on_click(cx.listener(move |ws, _, window, cx| ws.reconnect_node(node, window, cx)))
        });
        Some(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .px(px(10.))
                .py(px(6.))
                .flex()
                .items_center()
                .gap(px(12.))
                .bg(self.theme.selection)
                .text_color(self.theme.foreground)
                .text_size(px(13.))
                .child(
                    div()
                        .flex_1()
                        .children(text.lines().map(|l| div().child(l.to_owned()))),
                )
                .children(change_user)
                .children(button)
                .into_any_element(),
        )
    }

    /// The window's notice, else the active node's, small, in the
    /// content's top-right corner.
    pub(super) fn notice(&self) -> Option<gpui::AnyElement> {
        let message = self.notice.clone().or_else(|| {
            let node = self.active_key()?.node()?;
            self.nodes.get(node)?.notice.clone()
        })?;
        Some(
            div()
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .max_w(px(420.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(4.))
                .bg(self.theme.selection)
                .border_1()
                .border_color(self.theme.ansi[1].opacity(0.6))
                .text_color(self.theme.foreground)
                .text_size(px(12.))
                .child(message)
                .into_any_element(),
        )
    }

    /// The body of a node with nothing else to show.
    pub(super) fn status_body(&self, node: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let session = self.nodes[node].node.read(cx);
        let host = session.host.clone();
        let title = session.label().to_owned();
        let change_user = session.change_user_offered();
        let (text, can_reconnect) = match &session.state {
            NodeState::Connecting => match session.note() {
                Some(note) => (note.to_owned(), false),
                None => (format!("Connecting to {host}…"), false),
            },
            NodeState::Waiting { reason } => (reason.clone(), false),
            NodeState::Disconnected { reason } => (reason.clone(), true),
            state @ NodeState::Ended { .. } => (state.ended_text().unwrap_or_default(), true),
            NodeState::Attached => ("No windows. ⌘T opens one.".to_owned(), false),
            NodeState::Plain { hint } => (hint.clone(), false),
        };
        let muted = self.theme.ansi[8];
        div()
            .id("status-body")
            .track_focus(&self.status_focus)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_color(self.theme.foreground)
                    .children(text.lines().map(|l| div().child(l.to_owned()))),
            )
            .children(can_reconnect.then(|| {
                div()
                    .flex()
                    .gap(px(8.))
                    .child(self.button("status-reconnect", "Reconnect ⌘R").on_click(
                        cx.listener(move |ws, _, window, cx| ws.reconnect_node(node, window, cx)),
                    ))
                    .when(change_user, |d| {
                        d.child(self.button("status-change-user", CHANGE_USER).on_click(
                            cx.listener(move |ws, _, window, cx| ws.change_user(node, window, cx)),
                        ))
                    })
                    .child(self.button("status-remove", "Remove").on_click(
                        cx.listener(move |ws, _, window, cx| ws.remove_node(node, window, cx)),
                    ))
            }))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child("⌘W closes this node"),
            )
            .into_any_element()
    }

    /// Measures the content area in cells at layout; a change is applied
    /// after this frame.
    pub(super) fn sizer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let current = self.content_size;
        canvas(
            move |bounds, window, cx| {
                let size = size_for_bounds(bounds.size, cell_metrics(window));
                if current != Some(size) {
                    let this = this.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = this.update(cx, |ws, cx| ws.set_content_size(size, cx));
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}
