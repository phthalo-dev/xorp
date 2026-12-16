use super::*;
use gpui::{EventEmitter, SharedString};

use super::status_bar;
use crate::icons::{Icon, icon};
use crate::keymap::{MenuClose, SESSION_MENU_CONTEXT};
use crate::sidebar::Tooltip;

/// The session menu's last item.
pub(super) const CONNECT_VIA_SSH: &str = "Connect via SSH…";
const SESSION_MENU_WIDTH: f32 = 220.;
/// Space between the Terminal panel's edges and its text, as in Zed.
const TERMINAL_PAD_X: f32 = 10.;
const TERMINAL_PAD_TOP: f32 = 4.;
/// Opacity of the black veil over a session's screen while it is down.
const DOWN_VEIL: f32 = 0.45;
/// The empty Terminal panel's text.
const NO_SESSION_TEXT: &str = "No shell open. + connects via SSH.";

pub(super) struct NodeEntry {
    pub(super) node: Entity<NodeSession>,
    /// Containers to enter (a tmux window each) once the node is attached.
    pub(super) queued: Vec<Container>,
    /// Its last window was closed from its tab: when the session ends, the
    /// node closes too rather than leaving a reconnect tab behind.
    pub(super) close_on_end: bool,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMenuEvent {
    /// A new window in the session at this place in the menu.
    Session(usize),
    Connect,
    Close,
}

/// The Terminal panel's `⌄` menu: each open session (a new window in it),
/// then Connect via SSH….
pub struct SessionMenu {
    sessions: Vec<String>,
    focus_handle: FocusHandle,
}

impl EventEmitter<SessionMenuEvent> for SessionMenu {}

impl SessionMenu {
    pub fn new(sessions: Vec<String>, cx: &mut Context<Self>) -> Self {
        SessionMenu {
            sessions,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Every item's text, in order.
    pub fn labels(&self) -> Vec<String> {
        let mut labels = self.sessions.clone();
        labels.push(CONNECT_VIA_SSH.to_owned());
        labels
    }

    /// Item `i`, as clicked.
    pub fn choose(&mut self, i: usize, cx: &mut Context<Self>) {
        if i < self.sessions.len() {
            cx.emit(SessionMenuEvent::Session(i));
        } else if i == self.sessions.len() {
            cx.emit(SessionMenuEvent::Connect);
        }
    }
}

impl Focusable for SessionMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SessionMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let sessions = self.sessions.len();
        let rows = self.labels().into_iter().enumerate().map(|(i, label)| {
            div()
                .id(("session-menu-item", i))
                .h(px(24.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .cursor_pointer()
                .hover(|s| s.bg(c.ghost_element_hover))
                .when(i == sessions && sessions > 0, |d| {
                    d.border_t_1().border_color(c.border_variant)
                })
                .child(label)
                .on_click(cx.listener(move |menu, _, _, cx| menu.choose(i, cx)))
        });
        div()
            .id("session-menu")
            .key_context(SESSION_MENU_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &MenuClose, _, cx| cx.emit(SessionMenuEvent::Close)))
            // A press inside never reaches the backdrop behind.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .w(px(SESSION_MENU_WIDTH))
            .p(px(4.))
            .flex()
            .flex_col()
            .rounded(px(6.))
            .border_1()
            .border_color(c.border)
            .bg(c.surface_background)
            .shadow_lg()
            .text_color(c.text)
            .text_size(px(13.))
            .children(rows)
    }
}

/// The open session menu, anchored at `anchor` (window coordinates): its
/// sessions' nodes, in its order; focus goes back to `return_focus` when it
/// closes.
pub(super) struct SessionMenuState {
    pub(super) view: Entity<SessionMenu>,
    nodes: Vec<Entity<NodeSession>>,
    anchor: Point<Pixels>,
    pub(super) return_focus: Option<FocusHandle>,
    _events: Subscription,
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
            self.show_node(index, window, cx);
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
        self.show_node(index, window, cx);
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
        // tmux is sized only while the panel shows; a hidden one sizes it
        // once shown.
        if let Some(size) = self.content_size {
            if self.terminal_shown() {
                node.update(cx, |node, _| node.set_client_size(size));
            } else {
                // Not sent: its attach starts at the last size, not 80x24.
                node.update(cx, |node, _| node.seed_client_size(size));
            }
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
        self.nodes.push(NodeEntry {
            node,
            queued: Vec::new(),
            close_on_end: false,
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
        self.show_node(index, window, cx);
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
        self.sync_guest_sessions(cx);
        self.save_open_nodes(cx);
        self.drag = None;
        // Its node numbers may have shifted.
        self.picker = None;
        self.rebuild(|key| without_node(key, index), window, cx);
        self.after_last_tab(window, cx);
    }

    /// With no tab left: the overview's title (else the app's), and the
    /// full-window add-server form if there is no server either.
    pub(super) fn after_last_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_tabs() {
            self.update_title(window, cx);
            if self.overlay.is_none() {
                if self.full_window() {
                    // The form fills the window: nothing stays over it.
                    self.drop_theme_picker(cx);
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
                if self.nodes[index].close_on_end && node.read(cx).state.can_reconnect() {
                    self.remove_node(index, window, cx);
                    return;
                }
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
    /// keeps its own). The Terminal panel's active tab while that is the
    /// zone and the panel shows, else the centre's.
    pub(super) fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        if self.modal_open() {
            return None;
        }
        let terminal = match self.zone {
            Zone::Terminal => self.terminal_target(cx),
            Zone::Centre => None,
        };
        Some(
            terminal
                .or_else(|| self.maximized_target(cx))
                .unwrap_or_else(|| self.centre_target(cx)),
        )
    }

    /// The Terminal panel's active tab's target, while the panel shows:
    /// its window's focused pane, its plain shell, else the status body
    /// (also the empty panel's).
    pub(super) fn terminal_target(&self, cx: &App) -> Option<FocusHandle> {
        if !self.panel_shown(PanelId::Terminal) {
            return None;
        }
        let handle = match self.active_key() {
            Some(TabKey::Window { node, window }) => self
                .focused_pane(node, window, cx)
                .map(|(_, pane)| pane.focus_handle(cx)),
            Some(TabKey::Plain { node }) => self.nodes[node]
                .node
                .read(cx)
                .plain_shell()
                .map(|shell| shell.focus_handle(cx)),
            _ => None,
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

    /// The Terminal panel's body size in cells, from layout. Every node's
    /// client follows it, but only while the panel shows; once shown again
    /// (or moved) it is sent once even if unchanged.
    pub(super) fn set_content_size(&mut self, size: TermSize, cx: &mut Context<Self>) {
        let changed = self.content_size != Some(size);
        self.content_size = Some(size);
        // Mid dock-drag: held back, sent once on release (over SSH, a
        // resize per cell crossed is a lot of traffic).
        if self.dock_drag.is_some() {
            self.resize_pending |= changed;
            return;
        }
        if !self.terminal_shown() || !(changed || self.resize_pending) {
            return;
        }
        self.resize_pending = false;
        for entry in &self.nodes {
            entry.node.update(cx, |node, _| node.set_client_size(size));
        }
    }

    /// The Terminal panel is drawn (its dock shown, it the dock's shown
    /// panel) and the window is on screen: tmux is sized only then.
    pub(super) fn terminal_shown(&self) -> bool {
        self.panel_shown(PanelId::Terminal) && self.window_visible
    }

    /// Notes whether the Terminal panel shows; going from hidden to shown,
    /// its next measure sizes tmux (once, at the size then).
    pub(super) fn sync_terminal_shown(&mut self, cx: &mut Context<Self>) {
        let shown = self.terminal_shown();
        if shown && !self.terminal_was_shown {
            self.resize_pending = true;
            cx.notify();
        }
        self.terminal_was_shown = shown;
    }

    /// Shows the Terminal panel (its dock, it the active panel there) and,
    /// with `focus`, focuses its active tab.
    pub fn show_terminal(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.update_layout(|l| l.show_panel(PanelId::Terminal), cx);
        if focus {
            self.zone = Zone::Terminal;
            self.focus_active(true, window, cx);
        }
    }

    /// ⌃`: from outside the Terminal panel, shows it and focuses its active
    /// tab; from inside, focuses the centre (the shown overview), restoring
    /// a maximized bottom dock first (the centre isn't drawn while it is).
    pub(super) fn focus_terminal(
        &mut self,
        _: &FocusTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() {
            return;
        }
        if !self.terminal_focus.contains_focused(window, cx) {
            if self.panel_available(PanelId::Terminal) {
                self.show_terminal(true, window, cx);
            }
            return;
        }
        if self.maximized() {
            self.update_layout(|l| l.clear_maximized(), cx);
        }
        self.zone = Zone::Centre;
        let target = self.centre_target(cx);
        window.focus(&target, cx);
        // Applied: later moves leave focus be until the target changes.
        self.last_target = Some(target);
        self.update_title(window, cx);
        cx.notify();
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

    /// The Terminal panel's `+`: ⌘T on the active session; with no session
    /// open, the connect overlay.
    pub(super) fn plus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() {
            return;
        }
        if self.nodes.is_empty() {
            self.open_connect(None, window, cx);
        } else {
            self.new_tab(&NewTab, window, cx);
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
        }
    }

    /// A tab's close button: a live tmux tab closes its tmux window; a
    /// plain shell, a status tab or a tmux tab with no live link closes its
    /// node, as ⌘W does.
    pub(super) fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs_live() {
            return;
        }
        let Some(key) = self.order.get(index).cloned() else {
            return;
        };
        match key {
            TabKey::Window { node, .. } if self.nodes[node].node.read(cx).state.can_reconnect() => {
                self.remove_node(node, window, cx)
            }
            TabKey::Window { node, window: id } => {
                // Its last window: the session ends with it, and the node
                // goes too.
                if self.nodes[node].node.read(cx).windows().len() <= 1 {
                    self.nodes[node].close_on_end = true;
                }
                self.nodes[node]
                    .node
                    .update(cx, |node, _| node.kill_window(id));
            }
            TabKey::Plain { node } | TabKey::Status { node } => self.remove_node(node, window, cx),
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
        self.zone = Zone::Terminal;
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

    /// ⌘⇧[ / ⌘⇧]: the Terminal panel's previous or next tab, shown and
    /// focused, from anywhere.
    pub(super) fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_live() {
            let next = step_tab(self.order.len(), self.active.unwrap_or(0), forward);
            self.activate_index(next, window, cx);
            self.show_terminal(true, window, cx);
        }
    }

    /// ⌘1…⌘9: the Terminal panel's tab `n`, shown and focused, from
    /// anywhere. No such tab leaves the selection as it is.
    pub(super) fn select_tab_n(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_live() {
            let i = select_tab(&self.order, n);
            self.activate_index(i, window, cx);
            self.show_terminal(true, window, cx);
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
        let theme = cx.theme().clone();
        let c = &theme.colors;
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
                            // A veil, not a surface: no role for its alpha.
                            overlay().bg(c.terminal_background.opacity(INACTIVE_VEIL_ALPHA))
                        }))
                        .children(
                            (split && active)
                                .then(|| overlay().border_1().border_color(c.border_focused)),
                        ),
                )
            })
            .collect();

        let dividers: Vec<_> = layout
            .dividers()
            .into_iter()
            .enumerate()
            .map(|(i, divider)| {
                let gap = cell_bounds(divider_rect(&divider), origin, cell);
                let line = div().absolute().bg(c.border);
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
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        crate::button::button(
            id,
            label,
            crate::button::ButtonStyle::Accent,
            true,
            &cx.theme().colors,
        )
        // Keep the press from starting a selection underneath.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }

    /// M1's banner over a disconnected (or reconnecting) node's windows.
    pub(super) fn banner(&self, node: usize, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let session = self.nodes[node].node.read(cx);
        let change_user = session.change_user_offered().then(|| {
            self.button("change-user", CHANGE_USER, cx)
                .on_click(cx.listener(move |ws, _, window, cx| ws.change_user(node, window, cx)))
        });
        let (text, can_reconnect) = match &session.state {
            NodeState::Disconnected { reason } => (format!("Disconnected: {reason}"), true),
            NodeState::Connecting => (session.note().unwrap_or("Reconnecting…").to_owned(), false),
            _ => return None,
        };
        let button = can_reconnect.then(|| {
            self.button("reconnect", "Reconnect ⌘R", cx)
                .on_click(cx.listener(move |ws, _, window, cx| ws.reconnect_node(node, window, cx)))
        });
        Some(down_bar(
            &text,
            change_user
                .into_iter()
                .chain(button)
                .map(IntoElement::into_any_element)
                .collect(),
            c,
        ))
    }

    /// A plain shell's banner while it isn't connected: Back to connect and
    /// Reconnect when it offers them.
    fn plain_banner(
        &self,
        shell: &Entity<PlainShell>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let (text, actions) = {
            let s = shell.read(cx);
            (s.banner_text()?, s.offers_actions())
        };
        let button = |id: &'static str, label: &'static str| {
            crate::button::button(id, label, crate::button::ButtonStyle::Accent, true, c)
                // Keep the press from starting a selection underneath.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };
        let buttons = if actions {
            let back = shell.clone();
            let again = shell.clone();
            vec![
                button("back-to-connect", "Back to connect ⌘⇧N")
                    .on_click(move |_, _, cx| back.update(cx, |s, cx| s.request_connect_screen(cx)))
                    .into_any_element(),
                button("reconnect", "Reconnect ⌘R")
                    .on_click(move |_, window, cx| {
                        again.update(cx, |s, cx| s.start_reconnect(window, cx))
                    })
                    .into_any_element(),
            ]
        } else {
            Vec::new()
        };
        Some(down_bar(&text, buttons, c))
    }

    /// While the active tab's session is down (disconnected or
    /// reconnecting): a veil over the whole terminal area, padding
    /// included, and its banner along the bottom edge to edge.
    fn down_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let banner = match self.active_key()? {
            TabKey::Window { node, .. } => self.banner(node, cx)?,
            TabKey::Plain { node } => {
                let shell = self.nodes[node].node.read(cx).plain_shell()?;
                self.plain_banner(&shell, cx)?
            }
            TabKey::Status { .. } => return None,
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .child(
                    div()
                        .debug_selector(|| "terminal-veil".into())
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        // A scrim over the old screen: no theme role for it.
                        .bg(gpui::black().opacity(DOWN_VEIL)),
                )
                .child(banner)
                .into_any_element(),
        )
    }

    /// The window's notice, small, in the top-right corner of the centre
    /// (of the window while the bottom dock is maximized).
    pub(super) fn window_notice(&self, cx: &App) -> Option<gpui::AnyElement> {
        self.notice_element("window-notice", self.notice.clone()?, cx)
    }

    /// The active node's notice, in the Terminal panel body's top-right
    /// corner.
    pub(super) fn node_notice(&self, cx: &App) -> Option<gpui::AnyElement> {
        let node = self.active_key()?.node()?;
        self.notice_element("node-notice", self.nodes.get(node)?.notice.clone()?, cx)
    }

    fn notice_element(
        &self,
        selector: &'static str,
        message: String,
        cx: &App,
    ) -> Option<gpui::AnyElement> {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        Some(
            div()
                .debug_selector(move || selector.into())
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .max_w(px(420.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(4.))
                .bg(c.elevated_surface_background)
                .border_1()
                .border_color(c.error.border)
                .text_color(c.text)
                .text_size(px(12.))
                .child(message)
                .into_any_element(),
        )
    }

    /// The body of a node with nothing else to show.
    pub(super) fn status_body(&self, node: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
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
                    .text_color(c.text)
                    .children(text.lines().map(|l| div().child(l.to_owned()))),
            )
            .children(can_reconnect.then(|| {
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        self.button("status-reconnect", "Reconnect ⌘R", cx)
                            .on_click(cx.listener(move |ws, _, window, cx| {
                                ws.reconnect_node(node, window, cx)
                            })),
                    )
                    .when(change_user, |d| {
                        d.child(self.button("status-change-user", CHANGE_USER, cx).on_click(
                            cx.listener(move |ws, _, window, cx| ws.change_user(node, window, cx)),
                        ))
                    })
                    .child(self.button("status-remove", "Remove", cx).on_click(
                        cx.listener(move |ws, _, window, cx| ws.remove_node(node, window, cx)),
                    ))
            }))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(c.text_muted)
                    .child("⌘W closes this node"),
            )
            .into_any_element()
    }

    /// Measures the Terminal panel's body in cells at layout; a change (or
    /// any size, with a resize pending) is applied after this frame.
    pub(super) fn sizer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let current = self.content_size;
        let pending = self.resize_pending;
        canvas(
            move |bounds, window, cx| {
                let size = size_for_bounds(bounds.size, cell_metrics(window));
                if current != Some(size) || pending {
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

impl Workspace {
    // ---- the Terminal panel ----

    /// The Terminal panel's body: its tab strip (a tab per tmux window,
    /// plain shell or status, then `+` and `⌄`) over the active tab. Terminal
    /// commands bind here, so they act only while it has focus.
    pub(super) fn terminal_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let tabs = self
            .order
            .iter()
            .enumerate()
            .map(|(i, key)| TabView {
                label: self.label(key, cx),
                active: self.active == Some(i),
                dimmed: self.tab_dimmed(key, cx),
            })
            .collect();
        let this = cx.weak_entity();
        let closer = this.clone();
        let tab_bar = render_tab_bar(
            tabs,
            c,
            move |i, window, cx| {
                let _ = this.update(cx, |ws, cx| {
                    if ws.tabs_live() {
                        ws.activate_index(Some(i), window, cx);
                        ws.focus_active(true, window, cx);
                    }
                });
            },
            move |i, window, cx| {
                let _ = closer.update(cx, |ws, cx| ws.close_tab(i, window, cx));
            },
        );
        // The status bar's icon-button style.
        let strip_button = |id: &'static str, glyph: Icon| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_none()
                .size(px(status_bar::BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(c.ghost_element_hover))
                .child(icon(glyph, c.icon_muted))
        };
        let plus = strip_button("terminal-plus", Icon::Plus)
            .tooltip(|_, cx| {
                cx.new(|_| Tooltip(SharedString::from("New terminal")))
                    .into()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|ws, _, window, cx| ws.plus(window, cx)));
        let more = strip_button("terminal-sessions", Icon::ChevronDown)
            .tooltip(|_, cx| cx.new(|_| Tooltip(SharedString::from("Sessions"))).into())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    ws.open_session_menu(e.position, window, cx);
                }),
            );
        // Zed's tab row: each tab is outlined, the active one opens onto the
        // terminal below (no line under it), and the buttons sit in their
        // own outlined cell at the end.
        let buttons = div()
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .gap(px(2.))
            .px(px(6.))
            .border_l_1()
            .border_b_1()
            .border_color(c.border)
            .child(plus)
            .child(more);
        let strip = div()
            .debug_selector(|| "terminal-strip".into())
            .flex_none()
            .h(px(TAB_BAR_HEIGHT))
            .w_full()
            .flex()
            .bg(c.tab_bar_background)
            .child(div().flex_1().min_w_0().h_full().child(tab_bar))
            .child(buttons);

        // The terminal's own colour fills the whole area, padding and the
        // part-cell remainder round the panes included, so no other surface
        // shows at its edges. The sizer measures the padded inside.
        let content = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(c.terminal_background)
            .pt(px(TERMINAL_PAD_TOP))
            .px(px(TERMINAL_PAD_X))
            .child(
                div()
                    .debug_selector(|| "terminal-content".into())
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .child(self.terminal_body(window, cx))
                    .child(self.sizer(cx)),
            )
            .children(self.down_overlay(cx))
            .children(self.node_notice(cx))
            .children(self.drag.is_some().then(|| self.drag_tracker(cx)));

        div()
            .id("terminal-panel")
            .key_context(TERMINAL_PANEL_CONTEXT)
            .track_focus(&self.terminal_focus)
            .on_action(cx.listener(Self::container_shell))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_pane))
            .on_action(cx.listener(Self::reconnect))
            .on_action(cx.listener(|ws, _: &SplitRight, _, cx| ws.split(true, cx)))
            .on_action(cx.listener(|ws, _: &SplitDown, _, cx| ws.split(false, cx)))
            .on_action(cx.listener(|ws, _: &FocusLeft, w, cx| ws.focus_dir(Direction::Left, w, cx)))
            .on_action(
                cx.listener(|ws, _: &FocusRight, w, cx| ws.focus_dir(Direction::Right, w, cx)),
            )
            .on_action(cx.listener(|ws, _: &FocusUp, w, cx| ws.focus_dir(Direction::Up, w, cx)))
            .on_action(cx.listener(|ws, _: &FocusDown, w, cx| ws.focus_dir(Direction::Down, w, cx)))
            .size_full()
            .flex()
            .flex_col()
            .child(strip)
            .child(content)
            .into_any_element()
    }

    /// The active Terminal tab's body; with none, a line saying how to
    /// open one.
    fn terminal_body(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        match self.active_key() {
            Some(TabKey::Window { node, window: id }) => self.window_body(node, id, window, cx),
            Some(TabKey::Plain { node }) => match self.nodes[node].node.read(cx).plain_shell() {
                Some(shell) => shell.into_any_element(),
                None => self.status_body(node, cx),
            },
            Some(TabKey::Status { node }) => self.status_body(node, cx),
            None => div()
                .id("terminal-empty")
                .track_focus(&self.status_focus)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(c.text_muted)
                .child(NO_SESSION_TEXT)
                .into_any_element(),
        }
    }

    // ---- the session menu ----

    /// The `⌄` menu at `anchor`, focused: the open sessions (not plain
    /// shells, which have no windows), then Connect via SSH…. Not over
    /// another modal.
    pub(super) fn open_session_menu(
        &mut self,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() {
            return;
        }
        let nodes: Vec<Entity<NodeSession>> = self
            .nodes
            .iter()
            .filter(|e| !matches!(e.node.read(cx).state, NodeState::Plain { .. }))
            .map(|e| e.node.clone())
            .collect();
        let labels = nodes.iter().map(|n| n.read(cx).label()).collect();
        let view = cx.new(|cx| SessionMenu::new(labels, cx));
        let events = cx.subscribe_in(&view, window, Self::on_session_menu_event);
        let return_focus = window.focused(cx);
        window.focus(&view.focus_handle(cx), cx);
        self.session_menu = Some(SessionMenuState {
            view,
            nodes,
            anchor,
            return_focus,
            _events: events,
        });
        cx.notify();
    }

    fn on_session_menu_event(
        &mut self,
        _: &Entity<SessionMenu>,
        event: &SessionMenuEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match *event {
            SessionMenuEvent::Session(i) => {
                let node = self
                    .session_menu
                    .as_ref()
                    .and_then(|m| m.nodes.get(i).cloned());
                self.close_session_menu(window, cx);
                // Closed since the menu opened: nothing.
                if let Some(node) = node.filter(|n| self.node_index(n).is_some()) {
                    node.update(cx, |node, _| node.new_window(None, None));
                }
            }
            SessionMenuEvent::Connect => {
                self.session_menu = None;
                self.open_connect(None, window, cx);
            }
            SessionMenuEvent::Close => self.close_session_menu(window, cx),
        }
    }

    /// Closes the session menu, giving focus back to where it was.
    fn close_session_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.session_menu.take() else {
            return;
        };
        match menu.return_focus {
            Some(handle) => window.focus(&handle, cx),
            None => self.focus_active(true, window, cx),
        }
        cx.notify();
    }

    /// The open session menu at its anchor, over a transparent backdrop
    /// whose press closes it.
    pub(super) fn session_menu_layer(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let menu = self.session_menu.as_ref()?;
        Some(
            div()
                .id("session-menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|ws, _, window, cx| ws.close_session_menu(window, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|ws, _, window, cx| ws.close_session_menu(window, cx)),
                )
                .child(
                    anchored()
                        .position(menu.anchor)
                        .snap_to_window_with_margin(px(8.))
                        .child(menu.view.clone()),
                )
                .into_any_element(),
        )
    }
}

/// The bar along the Terminal panel's bottom edge while a session is down:
/// `text` (one line per line) and its buttons.
fn down_bar(
    text: &str,
    buttons: Vec<gpui::AnyElement>,
    c: &crate::theme::resolve::ThemeColors,
) -> gpui::AnyElement {
    div()
        .debug_selector(|| "terminal-banner".into())
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .px(px(10.))
        .py(px(6.))
        .flex()
        .items_center()
        .gap(px(12.))
        .bg(c.elevated_surface_background)
        .text_color(c.text)
        .text_size(px(13.))
        .cursor(gpui::CursorStyle::Arrow)
        .child(
            div()
                .flex_1()
                .children(text.lines().map(|l| div().child(l.to_owned()))),
        )
        .children(buttons)
        .into_any_element()
}
