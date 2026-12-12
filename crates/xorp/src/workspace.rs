//! `Workspace`: the window's root. With no node it is the connect view,
//! full-window, as in M1. With nodes it is a tab bar across them (tmux
//! windows as `{host}: {name}`, a plain shell or a status tab as `{host}`)
//! over the active tab's body, and ⌘⇧N opens the connect view as a centered
//! overlay (Esc closes it).
//!
//! Nodes stay in the order they were added; a tab's `node` is its index.
//! Closing a node drops it, which detaches: the tmux session lives on.
//!
//! The content area below the tab bar is measured at layout, in cells, and
//! every node's tmux client is sized to it (`set_client_size`) whenever it
//! changes: window resizes and the tab bar appearing. Never from node or
//! layout events, so another tmux client's resize cannot start a ping-pong.
//!
//! Focus follows the active tab: its window's focused pane (first in layout
//! order until another is chosen), the plain shell, or the status body. It
//! moves only when that target changes (tab switch, pane created or closed,
//! overlay closed), so it never fights a find bar or a prompt inside a tab.

use std::collections::HashMap;

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, canvas, div, px,
};
use xorp_ssh::{HostSpec, SshConnection};
use xorp_terminal::TermSize;
use xorp_tmux::{PaneId, WindowId};

use crate::connect_view::{AlreadyOpen, ConnectView, OnConnected};
use crate::keymap::{
    AddNode, CancelConnect, ClosePane, NewTab, NextTab, PrevTab, Reconnect, SelectTab1, SelectTab2,
    SelectTab3, SelectTab4, SelectTab5, SelectTab6, SelectTab7, SelectTab8, SelectTab9,
    WORKSPACE_CONTEXT,
};
use crate::node::{NodeEvent, NodeSession, NodeState};
use crate::plain_shell::{PlainShell, TerminalEvent};
use crate::settings;
use crate::tab_bar::{
    NodeTabs, TabKey, TabView, render_tab_bar, retarget, select_tab, step_tab, tab_order,
    without_node,
};
use crate::terminal::{TerminalPane, cell_metrics, size_for_bounds};
use crate::theme::TerminalTheme;

pub const APP_TITLE: &str = "Xorp";
const OVERLAY_WIDTH: f32 = 620.;
const OVERLAY_HEIGHT: f32 = 500.;

/// Hosts compare as typed, trimmed and lowercased: `PVE1 ` is `pve1`.
pub fn host_key(host: &str) -> String {
    host.trim().to_lowercase()
}

struct NodeEntry {
    node: Entity<NodeSession>,
    host_key: String,
    /// The focused pane of each window, once one was chosen.
    focused: HashMap<WindowId, PaneId>,
    /// False once the session ended, until the next attach: the old windows
    /// are dead, so the node shows its status tab instead.
    show_windows: bool,
    _events: Subscription,
    _observe: Subscription,
    _plain_events: Option<Subscription>,
}

pub struct Workspace {
    nodes: Vec<NodeEntry>,
    order: Vec<TabKey>,
    /// Index into `order`.
    active: Option<usize>,
    /// Full-window with no nodes, else the add-node overlay while open.
    connect: Option<Entity<ConnectView>>,
    /// The status body's, so a status tab can hold keyboard focus.
    status_focus: FocusHandle,
    /// What focus was last moved to; focus moves again only when the active
    /// tab's target differs.
    last_target: Option<FocusHandle>,
    /// The content area below the tab bar, in cells, as last laid out.
    content_size: Option<TermSize>,
    theme: TerminalTheme,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title(APP_TITLE);
        Self {
            nodes: Vec::new(),
            order: Vec::new(),
            active: None,
            connect: Some(Self::connect_view(None, window, cx)),
            status_focus: cx.focus_handle(),
            last_target: None,
            content_size: None,
            theme: TerminalTheme::default_dark(),
        }
    }

    fn connect_view(
        host: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConnectView> {
        let this = cx.weak_entity();
        let on_connected: OnConnected = Box::new(move |host, spec, connection, window, cx| {
            let _ = this.update(cx, |ws, cx| ws.add_node(host, spec, connection, window, cx));
        });
        let this = cx.weak_entity();
        let already_open: AlreadyOpen = Box::new(move |host, window, cx| {
            this.update(cx, |ws, cx| ws.focus_host(host, window, cx))
                .unwrap_or(false)
        });
        let view = cx.new(|cx| {
            let mut view = ConnectView::new(settings::settings_path(), on_connected, window, cx);
            view.set_already_open(already_open);
            view
        });
        if let Some(host) = host {
            view.update(cx, |view, cx| view.set_host(host, window, cx));
        }
        view
    }

    // ---- nodes ----

    fn add_node(
        &mut self,
        host: String,
        spec: HostSpec,
        connection: SshConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Checked before connecting too; this catches a host opened since.
        if self.focus_host(&host, window, cx) {
            return;
        }
        let key = host_key(&host);
        let node = cx.new(|cx| NodeSession::connect(host, spec, connection, window, cx));
        if let Some(size) = self.content_size {
            node.update(cx, |node, _| node.set_client_size(size));
        }
        let events = cx.subscribe_in(&node, window, Self::on_node_event);
        // Panes appear on their first output without an event: follow the
        // node's notify to show and focus them.
        let observe = cx.observe_in(&node, window, |ws, node, window, cx| {
            let active_node = ws.active_key().map(|k| k.node());
            if active_node.is_some() && active_node == ws.node_index(&node) {
                ws.focus_active(false, window, cx);
            }
            cx.notify();
        });
        self.nodes.push(NodeEntry {
            node,
            host_key: key,
            focused: HashMap::new(),
            show_windows: true,
            _events: events,
            _observe: observe,
            _plain_events: None,
        });
        let index = self.nodes.len() - 1;
        self.connect = None;
        self.rebuild(Some, window, cx);
        self.activate_node(index, window, cx);
    }

    /// If `host` is already open: closes the overlay, focuses the node's
    /// first tab and returns `true`.
    fn focus_host(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let key = host_key(host);
        let Some(index) = self.nodes.iter().position(|e| e.host_key == key) else {
            return false;
        };
        self.connect = None;
        self.last_target = None;
        self.activate_node(index, window, cx);
        true
    }

    /// Drops the node (detaching it). With none left, the full-window
    /// connect view returns.
    fn remove_node(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.nodes.len() {
            return;
        }
        self.nodes.remove(index);
        self.rebuild(|key| without_node(key, index), window, cx);
        if self.nodes.is_empty() && self.connect.is_none() {
            self.connect = Some(Self::connect_view(None, window, cx));
            window.set_window_title(APP_TITLE);
        }
        cx.notify();
    }

    fn node_index(&self, node: &Entity<NodeSession>) -> Option<usize> {
        self.nodes.iter().position(|e| e.node == *node)
    }

    fn on_node_event(
        &mut self,
        node: &Entity<NodeSession>,
        event: &NodeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.node_index(node) else {
            return;
        };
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
                self.nodes[index].focused.retain(|_, p| p != pane);
                self.rebuild(Some, window, cx);
            }
            NodeEvent::StateChanged => {
                self.on_state_changed(index, window, cx);
                self.rebuild(Some, window, cx);
            }
            NodeEvent::WindowsChanged | NodeEvent::WindowLayout(_) => {
                self.rebuild(Some, window, cx);
            }
        }
    }

    fn on_state_changed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let node = self.nodes[index].node.read(cx);
        let state = node.state.clone();
        let plain = node.plain_shell();
        let entry = &mut self.nodes[index];
        match state {
            NodeState::Ended => entry.show_windows = false,
            NodeState::Attached => entry.show_windows = true,
            _ => {}
        }
        if entry._plain_events.is_none()
            && let Some(shell) = plain
        {
            entry._plain_events = Some(cx.subscribe_in(&shell, window, Self::on_plain_event));
        }
    }

    /// A disconnected plain shell asked to go back to connect: drop its node
    /// and open the add-node overlay with its host.
    fn on_plain_event(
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
        self.open_overlay(Some(host), window, cx);
    }

    // ---- tabs ----

    fn node_tabs(&self, cx: &App) -> Vec<NodeTabs> {
        self.nodes
            .iter()
            .map(|entry| {
                let node = entry.node.read(cx);
                match &node.state {
                    NodeState::Plain { .. } if node.plain_shell().is_some() => NodeTabs::Plain,
                    NodeState::Plain { .. } | NodeState::Ended => NodeTabs::Status,
                    _ if !entry.show_windows => NodeTabs::Status,
                    _ => {
                        NodeTabs::Windows(node.windows().iter().map(|w| (w.id, w.index)).collect())
                    }
                }
            })
            .collect()
    }

    /// Recomputes the tabs; the active tab follows [`retarget`]. `map`
    /// renumbers old keys (a removed node's are `None`).
    fn rebuild(
        &mut self,
        map: impl Fn(TabKey) -> Option<TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old = std::mem::take(&mut self.order);
        self.order = tab_order(&self.node_tabs(cx));
        self.active = match self.active {
            Some(active) => retarget(&old, &self.order, active, map),
            None => (!self.order.is_empty()).then_some(0),
        };
        self.after_change(window, cx);
    }

    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.nodes.is_empty() {
            let title = self
                .active_key()
                .map(|key| self.label(key, cx))
                .unwrap_or_else(|| APP_TITLE.to_owned());
            window.set_window_title(&title);
        }
        self.focus_active(false, window, cx);
        cx.notify();
    }

    fn active_key(&self) -> Option<TabKey> {
        self.active.and_then(|i| self.order.get(i).copied())
    }

    fn activate(&mut self, key: TabKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.order.iter().position(|k| *k == key) {
            self.active = Some(i);
            self.after_change(window, cx);
        }
    }

    fn activate_index(&mut self, i: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = i.and_then(|i| self.order.get(i).copied()) {
            self.activate(key, window, cx);
        }
    }

    /// The node's first tab.
    fn activate_node(&mut self, node: usize, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.order.iter().position(|k| k.node() == node);
        self.activate_index(first, window, cx);
    }

    fn label(&self, key: TabKey, cx: &App) -> String {
        let node = self.nodes[key.node()].node.read(cx);
        match key {
            TabKey::Window { window, .. } => {
                let name = node
                    .windows()
                    .iter()
                    .find(|w| w.id == window)
                    .map(|w| w.name.as_str())
                    .unwrap_or("");
                format!("{}: {name}", node.host)
            }
            TabKey::Plain { .. } | TabKey::Status { .. } => node.host.clone(),
        }
    }

    /// The window's focused pane: the chosen one while it exists, else the
    /// first pane in layout order that has an entity.
    fn focused_pane(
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

    /// Where keyboard focus belongs; `None` while the overlay is open (it
    /// keeps its own) or with no tab.
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        if self.connect.is_some() {
            return None;
        }
        let handle = match self.active_key()? {
            TabKey::Window { node, window } => self
                .focused_pane(node, window, cx)
                .map(|(_, pane)| pane.focus_handle(cx)),
            TabKey::Plain { node } => self.nodes[node]
                .node
                .read(cx)
                .plain_shell()
                .map(|shell| shell.focus_handle(cx)),
            TabKey::Status { .. } => None,
        };
        Some(handle.unwrap_or_else(|| self.status_focus.clone()))
    }

    /// Moves focus to the active tab's target if it changed since last time
    /// (or always, with `force`).
    fn focus_active(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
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
    fn set_content_size(&mut self, size: TermSize, cx: &mut Context<Self>) {
        if self.content_size == Some(size) {
            return;
        }
        self.content_size = Some(size);
        for entry in &self.nodes {
            entry.node.update(cx, |node, _| node.set_client_size(size));
        }
    }

    // ---- overlay ----

    fn open_overlay(&mut self, host: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        match (&self.connect, host) {
            // Never pull focus off an open host key prompt.
            (Some(view), None) => view.update(cx, |view, cx| {
                if !view.showing_prompt() {
                    view.focus_input(window, cx);
                }
            }),
            (Some(view), Some(host)) => {
                view.update(cx, |view, cx| view.set_host(host, window, cx));
            }
            (None, _) => self.connect = Some(Self::connect_view(host, window, cx)),
        }
        self.last_target = None;
        cx.notify();
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nodes.is_empty() || self.connect.is_none() {
            return;
        }
        self.connect = None;
        self.focus_active(true, window, cx);
        cx.notify();
    }

    // ---- actions ----

    /// Tab and pane actions are inert while the overlay is open.
    fn tabs_live(&self) -> bool {
        self.connect.is_none() && !self.nodes.is_empty()
    }

    fn add_node_action(&mut self, _: &AddNode, window: &mut Window, cx: &mut Context<Self>) {
        if !self.nodes.is_empty() {
            self.open_overlay(None, window, cx);
        }
    }

    /// Esc in the connect view with nothing of its own to cancel.
    fn cancel_connect(&mut self, _: &CancelConnect, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
    }

    fn new_tab(&mut self, _: &NewTab, _: &mut Window, cx: &mut Context<Self>) {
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
    fn close_pane(&mut self, _: &ClosePane, window: &mut Window, cx: &mut Context<Self>) {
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

    fn reconnect(&mut self, _: &Reconnect, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = self.active_key().filter(|_| self.tabs_live()) {
            self.reconnect_node(key.node(), window, cx);
        }
    }

    fn reconnect_node(&mut self, node: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.nodes.get(node) {
            entry.node.update(cx, |node, cx| node.reconnect(window, cx));
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_live() {
            let next = step_tab(self.order.len(), self.active.unwrap_or(0), forward);
            self.activate_index(next, window, cx);
        }
    }

    fn select(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs_live() {
            let i = select_tab(&self.order, n);
            self.activate_index(i, window, cx);
        }
    }

    // ---- rendering ----

    /// A tmux window's body. Task 10 lays out all its panes with dividers;
    /// for now the focused pane fills the content area at its grid size.
    fn window_body(&self, node: usize, window: WindowId, cx: &App) -> gpui::AnyElement {
        match self.focused_pane(node, window, cx) {
            Some((_, pane)) => pane.into_any_element(),
            None => div().size_full().into_any_element(),
        }
    }

    fn button(&self, id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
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
    fn banner(&self, node: usize, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let (text, can_reconnect) = match &self.nodes[node].node.read(cx).state {
            NodeState::Disconnected { reason } => (format!("Disconnected: {reason}"), true),
            NodeState::Connecting => ("Reconnecting…".to_owned(), false),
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
                .children(button)
                .into_any_element(),
        )
    }

    /// The body of a node with nothing else to show.
    fn status_body(&self, node: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let session = self.nodes[node].node.read(cx);
        let host = session.host.clone();
        let (text, can_reconnect) = match &session.state {
            NodeState::Connecting => (format!("Connecting to {host}…"), false),
            NodeState::Disconnected { reason } => (reason.clone(), true),
            NodeState::Ended => ("Session ended".to_owned(), true),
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
                    .child(host),
            )
            .child(
                div()
                    .max_w(px(560.))
                    .text_color(self.theme.foreground)
                    .children(text.lines().map(|l| div().child(l.to_owned()))),
            )
            .children(can_reconnect.then(|| {
                self.button("status-reconnect", "Reconnect ⌘R").on_click(
                    cx.listener(move |ws, _, window, cx| ws.reconnect_node(node, window, cx)),
                )
            }))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child("⌘W closes this node"),
            )
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.active_key() {
            Some(TabKey::Window { node, window }) => div()
                .relative()
                .size_full()
                .child(self.window_body(node, window, cx))
                .children(self.banner(node, cx))
                .into_any_element(),
            Some(TabKey::Plain { node }) => match self.nodes[node].node.read(cx).plain_shell() {
                Some(shell) => shell.into_any_element(),
                None => self.status_body(node, cx),
            },
            Some(TabKey::Status { node }) => self.status_body(node, cx),
            None => div().size_full().into_any_element(),
        }
    }

    /// Measures the content area in cells at layout; a change is applied
    /// after this frame.
    fn sizer(&self, cx: &mut Context<Self>) -> impl IntoElement {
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

    fn overlay(&self, view: Entity<ConnectView>) -> impl IntoElement {
        div()
            .id("add-node-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.45))
            .occlude()
            .child(
                div()
                    .w(px(OVERLAY_WIDTH))
                    .h(px(OVERLAY_HEIGHT))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(self.theme.selection)
                    .shadow_lg()
                    .child(view),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .relative()
            .size_full()
            .key_context(WORKSPACE_CONTEXT)
            .on_action(cx.listener(Self::add_node_action))
            .on_action(cx.listener(Self::cancel_connect))
            .on_action(cx.listener(Self::new_tab))
            .on_action(cx.listener(Self::close_pane))
            .on_action(cx.listener(Self::reconnect))
            .on_action(cx.listener(|ws, _: &PrevTab, w, cx| ws.step(false, w, cx)))
            .on_action(cx.listener(|ws, _: &NextTab, w, cx| ws.step(true, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab1, w, cx| ws.select(1, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab2, w, cx| ws.select(2, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab3, w, cx| ws.select(3, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab4, w, cx| ws.select(4, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab5, w, cx| ws.select(5, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab6, w, cx| ws.select(6, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab7, w, cx| ws.select(7, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab8, w, cx| ws.select(8, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab9, w, cx| ws.select(9, w, cx)))
            .bg(self.theme.background)
            .text_color(self.theme.foreground)
            .text_size(px(14.));

        if self.nodes.is_empty() {
            return root.children(self.connect.clone());
        }

        let tabs = self
            .order
            .iter()
            .enumerate()
            .map(|(i, &key)| {
                let entry = &self.nodes[key.node()];
                let state = &entry.node.read(cx).state;
                TabView {
                    label: self.label(key, cx),
                    active: self.active == Some(i),
                    dimmed: !matches!(state, NodeState::Attached | NodeState::Plain { .. }),
                }
            })
            .collect();
        let this = cx.weak_entity();
        let tab_bar = render_tab_bar(tabs, &self.theme, move |i, window, cx| {
            let _ = this.update(cx, |ws, cx| {
                if ws.connect.is_none() {
                    ws.activate_index(Some(i), window, cx);
                }
            });
        });

        let content = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(self.body(cx))
            .child(self.sizer(cx));

        root.flex()
            .flex_col()
            .child(tab_bar)
            .child(content)
            .children(self.connect.clone().map(|view| self.overlay(view)))
    }
}
