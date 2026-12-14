//! `Workspace`: the window's root. With no node and no Proxmox server it is
//! the add-server form, full-window; its `SSH only…` link switches to the
//! SSH connect view and that view's `Proxmox server…` link back. With
//! servers but no node it is an empty content area. With nodes it is a tab
//! bar across them (tmux windows as `{host}: {name}`, a plain shell or a
//! status tab as `{host}`) over the active tab's body. ⌘⇧N opens the
//! add-server form as a centered overlay (Esc closes it); a plain shell's
//! "back to connect" and a host-key reconnect open the connect view there,
//! prefilled. One overlay at a time.
//!
//! While a server is configured the sidebar's resource tree sits left of
//! the tabs (⌘B hides it, ⌘0 focuses it, Esc there returns focus to the
//! active tab); its visibility is saved, and dragging its right edge resizes
//! it (saved on release). The sidebar observes the servers
//! itself; the workspace's own observer acts (and notifies) only when the
//! first server is added or the last removed. A poll that changes the
//! sidebar's rows still re-renders the workspace (GPUI marks a notified
//! view's ancestors dirty), but the sidebar is embedded cached, so the
//! workspace's other re-renders don't re-render it.
//!
//! Below both, while a server is configured, the tasks panel's strip (⌘J
//! expands it to its list and focuses it, Esc there returns focus to the
//! active tab); whether it is expanded is saved. It is embedded cached at a
//! fixed height, like the sidebar. A task Xorp started that finishes shows
//! a window notice saying how it ended.
//!
//! A server row's menu manages the server: Edit… opens the add-server form
//! prefilled; Trust new certificate… (a changed certificate only) shows
//! both fingerprints and, on Trust, probes pinned to the presented one and
//! pins it only if that succeeds; Remove… (after its confirm) deletes it,
//! closing its tree nodes still waiting and keeping those with a shell
//! open as SSH-only nodes at their current address.
//! A refused certificate shows a window notice saying where to go (Trust
//! new certificate… for a changed one, Edit… for an untrusted one), once
//! per problem: a retry that hits the same one isn't told again.
//!
//! Nodes stay in the order they were added; a tab's `node` is its index.
//! Closing a node drops it, which detaches: the tmux session lives on.
//!
//! Enter on a guest row (or its menu's Open details) opens or focuses the
//! guest's detail tab ([`GuestDetail`], keyed by server and VMID, labelled
//! with the guest's name). Detail tabs sit among the nodes' tabs in the
//! order opened, are saved and restored with them, and close with ⌘W. Only
//! the active one's data polls, and none while the window is hidden. They
//! have no panes: ⌘D, ⌘⇧D, ⌘⌥arrows, ⌘T and ⌘R do nothing there.
//!
//! A node's detail tab ([`NodeDetail`], keyed by server and node name,
//! labelled with the node's name) opens from the node's menu (Open details)
//! or ⌘I on its sidebar row; ⌘I on a guest row opens the guest's tab. A
//! guest clicked in one of its who lists opens that guest's tab. It is
//! saved, restored and polled like a guest's detail tab. Enter on a node
//! row still opens its shell.
//!
//! SSH to a guest (its menu item, its Summary's button or an address's
//! SSH) opens or focuses the guest's own session ([`NodeOrigin::Guest`],
//! labelled with its name, its tree row marked while open). Its address is
//! resolved as it connects: the override, else the address clicked (this
//! connect only, never saved), else the detail tab's ranked addresses, or
//! one status, addresses and config fetch when there is no tab; with none
//! it waits. A network failure moves on to the next address; an auth
//! failure offers "Change user…". It logs in as the guest's user (root by
//! default), and is saved and restored like a tree node.
//!
//! The open nodes' host inputs are saved (`Settings::open_nodes`, in tab
//! order) whenever a node is added or closed, never on quit, and reopened
//! on launch: each restored node shows its status tab ("Connecting to …")
//! and connects in the background, all at once. One that fails says why
//! there, with Reconnect and Remove; one stopped by its host key reconnects
//! through the connect overlay, whose prompt confirms it.
//!
//! The content area below the tab bar is measured at layout, in cells, and
//! every node's tmux client is sized to it (`set_client_size`) whenever it
//! changes: window resizes and the tab bar appearing. Never from node or
//! layout events, so another tmux client's resize cannot start a ping-pong.
//!
//! Focus follows the active tab: its window's focused pane (tmux's active
//! pane on attach and for a new window, then the user's choice), the plain
//! shell, or the status body. It moves only when that target changes (tab
//! switch, pane created or closed, overlay closed), so it never fights a
//! find bar or a prompt inside a tab.
//!
//! A tmux window's panes are drawn at their tmux layout rects with the
//! dividers in the gaps between (`window_view`). ⌘D / ⌘⇧D ask tmux to split
//! the focused pane, ⌘⌥arrows and clicks move focus (and tmux's active pane),
//! and dragging a divider sends `resize-pane`; the picture changes only when
//! tmux reports the new layout.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Context, CursorStyle, DispatchPhase, Entity, FocusHandle, Focusable,
    FontWeight, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, StatefulInteractiveElement,
    StyleRefinement, Styled, Subscription, Task, Window, anchored, canvas, div, point,
    prelude::FluentBuilder, px,
};
use proxmox_api::PowerAction;
use proxmox_api::tls::{CertProblem, CertTrust, Fingerprint};
use xorp_ssh::{HostSpec, SshConnection};
use xorp_terminal::TermSize;
use xorp_tmux::{Divider, PaneId, Rect, WindowId};

use crate::action_menu::{
    ActionMenu, ActionMenuEvent, MenuItem, ServerAction, menu_for, server_action,
};
use crate::add_server::{AddServer, AddServerEvent};
use crate::charts::data::NodeData;
use crate::charts::node_view::{NodeDetail, NodeDetailEvent};
use crate::connect_view::{
    AlreadyOpen, ConnectView, OnConnected, SwitchToAddServer, TrustCancelled,
};
use crate::container_picker::{Container, ContainerPicker, PickerEvent};
use crate::guest_addr::{
    AddrFailure, AddrState, GuestAddr, addr_state, config_addrs, ssh_candidates,
};
use crate::guest_detail::summary::why_line;
use crate::guest_detail::view::detail_label;
use crate::guest_detail::{DetailData, GuestDetail, GuestDetailEvent};
use crate::host_key_prompt::{HostKeyPrompt, PromptEvent};
use crate::keymap::{
    AddServer as AddServerAction, CancelConnect, ClosePane, ContainerShell, FocusDown, FocusLeft,
    FocusRight, FocusSidebar, FocusUp, NewTab, NextTab, PrevTab, Reconnect, SelectTab1, SelectTab2,
    SelectTab3, SelectTab4, SelectTab5, SelectTab6, SelectTab7, SelectTab8, SelectTab9, SplitDown,
    SplitRight, ToggleSidebar, ToggleTasks, WORKSPACE_CONTEXT,
};
use crate::node::{NodeEvent, NodeSession, NodeState};
use crate::plain_shell::{PlainShell, TerminalEvent};
use crate::poll::PollKind;
use crate::servers::{
    self, ServerError, Servers, ServersEvent, TaskOutcome, retrust_applies, retrust_pin,
    ssh_address,
};
use crate::session::SshEnv;
use crate::settings::{self, ServerConfig};
use crate::sidebar::{Sidebar, SidebarEvent};
use crate::ssh_address_form::{SshAddressEvent, SshAddressForm};
use crate::tab_bar::{
    NodeTabs, TabGroup, TabKey, TabView, render_tab_bar, retarget, select_tab, step_tab, tab_order,
    without_node,
};
use crate::tasks::finish_notice;
use crate::tasks_panel::{STRIP_HEIGHT, TasksPanel, TasksPanelEvent};
use crate::terminal::{CellMetrics, TerminalPane, cell_metrics, size_for_bounds};
use crate::theme::TerminalTheme;
use crate::tree::RowKey;
use crate::tree_shell::{
    CHANGE_USER, GuestHost, GuestInfo, NodeOrigin, Primary, QueueStep, Removal, Restored,
    START_GUEST_FIRST, StartWait, WaitStep, details_action, forget_waits, guest_hosts, guest_name,
    guest_waiting_text, no_address_text, primary_action, prompt_cancelled, queued_step,
    removal_plan, restore_list, start_begun, start_finished, tree_containers, wait_step,
    waiting_text,
};
use crate::window_view::{
    Direction, ResizeThrottle, cell_bounds, closest_pane, divider_rect, drag_to_cells, neighbor,
    pane_bounds,
};

mod details;
mod guests;
mod server_admin;
mod terminal;

use details::{DetailEntry, NodeDetailEntry};
use guests::GuestFetch;
use server_admin::RetrustPrompt;
use terminal::{DividerDrag, NodeEntry, PickerState};

pub const APP_TITLE: &str = "Xorp";
const OVERLAY_WIDTH: f32 = 620.;
const OVERLAY_HEIGHT: f32 = 500.;
const ADD_SERVER_HEIGHT: f32 = 600.;
/// The empty content area's text, with servers but no node open.
const EMPTY_TEXT: &str = "Press ⌘⇧N to add a server";
const PICKER_HEIGHT: f32 = 480.;
const SSH_ADDRESS_HEIGHT: f32 = 170.;
/// The focused pane's outline, over the cursor color, when a window is split.
const FOCUS_BORDER_ALPHA: f32 = 0.45;
/// The veil over a split window's other panes, in the background color.
const INACTIVE_VEIL_ALPHA: f32 = 0.25;
/// The sidebar's resize handle, straddling its right edge.
const SIDEBAR_HANDLE_WIDTH: f32 = 6.;
/// How long a notice (a failed ⌘T or ⌘D, a failed power action) stays up.
const NOTICE_DURATION: Duration = Duration::from_secs(4);
/// A waiting guest session without its detail tab's addresses asks the
/// server for them at most this often (a user's SSH asks at once).
const GUEST_FETCH_EVERY: Duration = Duration::from_secs(10);

pub use crate::tree_shell::host_key;

/// What sits at a place in the tab bar, in the order opened: the next
/// node of `nodes`, the next detail tab of `details` or the next node tab
/// of `node_details`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Node,
    Detail,
    NodeDetail,
}

/// The place in `slots` of the `n`th slot of `kind`.
fn slot_position(slots: &[Slot], kind: Slot, n: usize) -> Option<usize> {
    slots
        .iter()
        .enumerate()
        .filter(|(_, s)| **s == kind)
        .nth(n)
        .map(|(i, _)| i)
}

/// The one open form, full-window or as an overlay.
enum Overlay {
    Connect {
        view: Entity<ConnectView>,
        _events: Subscription,
        _cancelled: Subscription,
    },
    AddServer {
        view: Entity<AddServer>,
        _events: Subscription,
    },
    /// "Set SSH address…" for `node` of server `server`.
    SshAddress {
        view: Entity<SshAddressForm>,
        server: String,
        node: String,
        _events: Subscription,
    },
    /// Guest `vmid`'s "Log in as…" (`user`) or "Set SSH address…".
    GuestSsh {
        view: Entity<SshAddressForm>,
        server: String,
        vmid: u32,
        user: bool,
        _events: Subscription,
    },
}

impl Overlay {
    fn view(&self) -> gpui::AnyView {
        match self {
            Overlay::Connect { view, .. } => view.clone().into(),
            Overlay::AddServer { view, .. } => view.clone().into(),
            Overlay::SshAddress { view, .. } | Overlay::GuestSsh { view, .. } => {
                view.clone().into()
            }
        }
    }

    fn height(&self) -> f32 {
        match self {
            Overlay::Connect { .. } => OVERLAY_HEIGHT,
            Overlay::AddServer { .. } => ADD_SERVER_HEIGHT,
            Overlay::SshAddress { .. } => SSH_ADDRESS_HEIGHT,
            // Room for a refused address's line.
            Overlay::GuestSsh { .. } => SSH_ADDRESS_HEIGHT + 24.,
        }
    }
}

pub struct Workspace {
    nodes: Vec<NodeEntry>,
    /// Guests' detail tabs, in the order opened.
    details: Vec<DetailEntry>,
    /// Nodes' detail tabs, in the order opened.
    node_details: Vec<NodeDetailEntry>,
    /// Nodes and detail tabs interleaved in the order opened: the tab
    /// bar's groups.
    slots: Vec<Slot>,
    /// The window is on screen (GPUI's visibility): a detail tab polls only
    /// while active and this holds.
    window_visible: bool,
    _visibility: Option<Subscription>,
    order: Vec<TabKey>,
    /// Index into `order`.
    active: Option<usize>,
    /// Full-window with no nodes and no servers, else the open overlay.
    overlay: Option<Overlay>,
    /// The status body's, so a status tab can hold keyboard focus.
    status_focus: FocusHandle,
    /// What focus was last moved to; focus moves again only when the active
    /// tab's target differs.
    last_target: Option<FocusHandle>,
    /// The content area below the tab bar, in cells, as last laid out.
    content_size: Option<TermSize>,
    /// The divider being dragged, if any.
    drag: Option<DividerDrag>,
    /// The container picker overlay. Never open with `overlay` (one overlay
    /// at a time).
    picker: Option<PickerState>,
    /// The ⌘↩ action menu. Never open with `overlay` or `picker`.
    menu: Option<MenuState>,
    /// A window-wide notice (a failed power action), until `_notice_timer`
    /// clears it. Shown instead of the active node's while up.
    notice: Option<String>,
    _notice_timer: Option<Task<()>>,
    theme: TerminalTheme,
    /// The configured Proxmox servers, polled while the app runs.
    servers: Entity<Servers>,
    /// Whether any server is configured, as last seen: the only thing about
    /// the servers the workspace itself draws (the sidebar follows the rest).
    has_servers: bool,
    _servers_observe: Option<Subscription>,
    _servers_events: Subscription,
    /// The resource tree, left of the tabs while a server is configured and
    /// it isn't hidden (⌘B).
    sidebar: Entity<Sidebar>,
    sidebar_settings: settings::SidebarSettings,
    _sidebar_events: Subscription,
    /// The tasks strip below the sidebar and tabs while a server is
    /// configured; ⌘J expands it to its list.
    tasks_panel: Entity<TasksPanel>,
    /// Saved as `tasks_expanded`.
    tasks_expanded: bool,
    /// The expanded panel's height, in logical pixels.
    tasks_height: f32,
    _tasks_events: Subscription,
    /// Containers started by "Start and enter", entered once their Start
    /// task ends OK.
    start_waits: Vec<StartWait>,
    /// "Trust new certificate…"'s prompt. Never open with another modal.
    retrust: Option<RetrustPrompt>,
    /// The pinned probe after Trust, for this server, until it answers.
    retrust_check: Option<(String, Task<()>)>,
    /// The settings file every save goes to; `None`: nothing is saved.
    settings_path: Option<PathBuf>,
    /// The sidebar's edge being dragged, if it is.
    sidebar_drag: Option<SidebarDrag>,
    /// The certificate problem each server's notice last told of: the same
    /// one again (each retry hits it) isn't told twice. Forgotten once the
    /// server polls fine.
    cert_notified: HashMap<String, CertProblem>,
    /// Each guest's one-shot address fetch (its SSH session has no detail
    /// tab's addresses to go by): when it was sent, and the request while
    /// in flight.
    guest_fetches: HashMap<(String, u32), GuestFetch>,
}

/// A sidebar resize in progress: the width follows the pointer's travel
/// since the press.
#[derive(Clone, Copy, Debug)]
struct SidebarDrag {
    start_x: Pixels,
    start_width: u32,
}

/// The sidebar's width after dragging its edge `delta` logical pixels from
/// `start_width`, within [`settings::SIDEBAR_MIN_WIDTH`]..=
/// [`settings::SIDEBAR_MAX_WIDTH`].
fn dragged_width(start_width: u32, delta: f32) -> u32 {
    let width = (start_width as f32 + delta).round();
    let (min, max) = (settings::SIDEBAR_MIN_WIDTH, settings::SIDEBAR_MAX_WIDTH);
    if width.is_nan() {
        return start_width.clamp(min, max);
    }
    (width.max(min as f32).min(max as f32)) as u32
}

/// The open action menu, for the row `key`, anchored at `anchor` (window
/// coordinates).
struct MenuState {
    view: Entity<ActionMenu>,
    key: RowKey,
    anchor: Point<Pixels>,
    _events: Subscription,
}

impl Workspace {
    /// Reopens the nodes saved as open; with none and no servers, the
    /// full-window add-server form. Settings from the user's settings file,
    /// secrets from the login Keychain.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_env(
            settings::settings_path(),
            secret_store(),
            SshEnv::system(),
            window,
            cx,
        )
    }

    /// [`Self::new`] over the settings file at `settings_path` (`None`:
    /// nothing is read or saved), the secrets in `secrets`, and `ssh` for
    /// every SSH session (installed as the app's [`SshEnv`]). Tests pass a
    /// temporary file, memory secrets, and a temporary known_hosts with a
    /// fake connector.
    pub fn with_env(
        settings_path: Option<PathBuf>,
        secrets: Arc<dyn proxmox_api::SecretStore>,
        ssh: SshEnv,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.set_global(ssh);
        window.set_window_title(APP_TITLE);
        let saved = settings_path
            .as_deref()
            .map(settings::Settings::load_or_default)
            .unwrap_or_default();
        let servers = cx.new(|cx| Servers::new(settings_path.clone(), secrets, cx));
        let mut sidebar_settings = saved.sidebar;
        sidebar_settings.width = sidebar_settings.clamped_width();
        let width = px(sidebar_settings.width as f32);
        let sidebar = cx.new(|cx| Sidebar::new(servers.clone(), width, cx));
        let sidebar_events = cx.subscribe_in(&sidebar, window, Self::on_sidebar_event);
        let tasks_expanded = saved.tasks_expanded;
        let tasks_height = saved.tasks_panel_height() as f32;
        let tasks_panel = cx.new(|cx| TasksPanel::new(servers.clone(), tasks_expanded, cx));
        let tasks_events = cx.subscribe_in(&tasks_panel, window, Self::on_tasks_event);
        let has_servers = servers.read(cx).iter().next().is_some();
        let servers_events = cx.subscribe_in(&servers, window, Self::on_servers_event);
        let mut ws = Self {
            nodes: Vec::new(),
            details: Vec::new(),
            node_details: Vec::new(),
            slots: Vec::new(),
            window_visible: true,
            _visibility: None,
            order: Vec::new(),
            active: None,
            overlay: None,
            status_focus: cx.focus_handle(),
            last_target: None,
            content_size: None,
            drag: None,
            picker: None,
            menu: None,
            notice: None,
            _notice_timer: None,
            theme: TerminalTheme::default_dark(),
            servers,
            has_servers,
            _servers_observe: None,
            _servers_events: servers_events,
            sidebar,
            sidebar_settings,
            _sidebar_events: sidebar_events,
            tasks_panel,
            tasks_expanded,
            tasks_height,
            _tasks_events: tasks_events,
            start_waits: Vec::new(),
            retrust: None,
            retrust_check: None,
            settings_path,
            sidebar_drag: None,
            cert_notified: HashMap::new(),
            guest_fetches: HashMap::new(),
        };
        ws.sync_sidebar(cx);
        // A hidden window (minimised, fully covered) polls no detail tab.
        ws._visibility = Some(
            cx.observe_window_visibility(window, |ws, visibility, _, cx| {
                ws.window_visible = visibility.is_visible();
                ws.sync_detail_visibility(cx);
            }),
        );
        // Only the first server added or the last removed changes what the
        // workspace draws. The last one removed with no node open: the
        // full-window form.
        ws._servers_observe =
            Some(
                cx.observe_in(&ws.servers, window, |ws, servers, window, cx| {
                    let has_servers = servers.read(cx).iter().next().is_some();
                    if has_servers == ws.has_servers {
                        return;
                    }
                    // Asked before the sidebar and tasks panel go from the
                    // frame.
                    let sidebar_focused = ws.sidebar.focus_handle(cx).contains_focused(window, cx)
                        || ws.tasks_panel.focus_handle(cx).contains_focused(window, cx);
                    ws.has_servers = has_servers;
                    ws.sync_sidebar(cx);
                    if ws.full_window() && ws.overlay.is_none() {
                        ws.overlay = Some(ws.add_server_view(window, cx));
                    }
                    if !has_servers && sidebar_focused {
                        ws.focus_active(true, window, cx);
                    }
                    cx.notify();
                }),
            );
        // A repeated host comes back once, a removed server's nodes and
        // detail tabs not at all: checked against the servers of this same
        // settings snapshot.
        let restored = restore_list(&saved);
        let dropped = restored.len() != saved.open_nodes.len();
        let servers = ws.servers.clone();
        if restored.is_empty() {
            if ws.full_window() {
                ws.overlay = Some(ws.add_server_view(window, cx));
            } else {
                window.focus(&ws.status_focus, cx);
            }
        } else {
            for entry in restored {
                let origin = match entry {
                    Restored::Node(origin) => origin,
                    // Waits for its server's data, as a tree node does.
                    Restored::Detail { server, vmid } => {
                        ws.push_detail(server, vmid, window, cx);
                        continue;
                    }
                    Restored::NodeDetail { server, node } => {
                        ws.push_node_detail(server, node, window, cx);
                        continue;
                    }
                };
                let node = match &origin {
                    NodeOrigin::Ssh { host } => {
                        let host = host.clone();
                        cx.new(|cx| NodeSession::restore(host, window, cx))
                    }
                    // Waits for its server's data; opens without a
                    // host key prompt, like an SSH node restored.
                    // Waits for its addresses; opens without a host key
                    // prompt.
                    NodeOrigin::Guest { server, vmid } => {
                        let name = servers.read(cx).guest_name(server, *vmid);
                        let name = guest_name(name.as_deref(), *vmid);
                        let reason = guest_waiting_text(&name);
                        cx.new(|_| NodeSession::guest_waiting(origin, name, reason))
                    }
                    NodeOrigin::Tree { server, .. } => {
                        let label = servers
                            .read(cx)
                            .state(server)
                            .map(|s| s.config.label.clone())
                            .unwrap_or_default();
                        cx.new(|_| NodeSession::waiting(origin, waiting_text(&label)))
                    }
                };
                ws.push_node(node, false, window, cx);
            }
            // An override is known at once.
            ws.resolve_waiting(None, window, cx);
            // With no active tab yet, the first one: the first node's.
            ws.rebuild(Some, window, cx);
        }
        if dropped {
            ws.save_open_nodes(cx);
        }
        ws
    }

    /// No tab and no server: the form fills the window and can't be closed.
    fn full_window(&self) -> bool {
        !self.has_tabs() && !self.has_servers
    }

    /// Any node or detail tab is open.
    fn has_tabs(&self) -> bool {
        !self.nodes.is_empty() || !self.details.is_empty() || !self.node_details.is_empty()
    }

    // ---- sidebar ----

    fn sidebar_shown(&self) -> bool {
        self.has_servers && self.sidebar_settings.visible
    }

    /// Tells the sidebar whether it is drawn, so a hidden one skips its
    /// rebuilds.
    fn sync_sidebar(&mut self, cx: &mut Context<Self>) {
        let shown = self.sidebar_shown();
        self.sidebar.update(cx, |s, cx| s.set_shown(shown, cx));
    }

    fn set_sidebar_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.sidebar_settings.visible == visible {
            return;
        }
        self.sidebar_settings.visible = visible;
        self.sync_sidebar(cx);
        if let Some(path) = &self.settings_path {
            save_sidebar(path, self.sidebar_settings);
        }
        cx.notify();
    }

    /// A press on the sidebar's edge at `x`.
    fn start_sidebar_drag(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if !self.sidebar_shown() {
            return;
        }
        self.sidebar_drag = Some(SidebarDrag {
            start_x: x,
            start_width: self.sidebar_settings.width,
        });
        cx.notify();
    }

    /// The pointer at `x` mid-resize (`released`: the resize is over). The
    /// width is saved only on release.
    fn sidebar_drag_to(&mut self, x: Pixels, released: bool, cx: &mut Context<Self>) {
        let Some(drag) = self.sidebar_drag else {
            return;
        };
        let width = dragged_width(drag.start_width, f32::from(x - drag.start_x));
        if width != self.sidebar_settings.width {
            self.set_sidebar_width(width, cx);
        }
        if released {
            self.sidebar_drag = None;
            if let Some(path) = &self.settings_path {
                save_sidebar(path, self.sidebar_settings);
            }
            cx.notify();
        }
    }

    fn set_sidebar_width(&mut self, width: u32, cx: &mut Context<Self>) {
        self.sidebar_settings.width = width;
        self.sidebar
            .update(cx, |s, cx| s.set_width(px(width as f32), cx));
        cx.notify();
    }

    /// ⌘B. Hiding it while it has focus gives focus to the active tab. Not
    /// over an overlay.
    fn toggle_sidebar(&mut self, _: &ToggleSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_servers || self.modal_open() {
            return;
        }
        let visible = !self.sidebar_settings.visible;
        self.set_sidebar_visible(visible, cx);
        if !visible && self.sidebar.focus_handle(cx).contains_focused(window, cx) {
            self.focus_active(true, window, cx);
        }
    }

    /// ⌘0: shows the sidebar if hidden and focuses it. Not over an overlay.
    fn focus_sidebar(&mut self, _: &FocusSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_servers || self.modal_open() {
            return;
        }
        self.set_sidebar_visible(true, cx);
        let handle = self.sidebar.focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Escape => self.focus_active(true, window, cx),
            SidebarEvent::Menu(key, anchor) => self.open_menu(key.clone(), *anchor, window, cx),
            SidebarEvent::Primary(key) => self.primary(key, window, cx),
            SidebarEvent::Details(key) => self.row_details(key, window, cx),
        }
    }

    /// ⌘I on a row: see [`details_action`].
    fn row_details(&mut self, key: &RowKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() {
            return;
        }
        let action = {
            let servers = self.servers.read(cx);
            let guest = match key {
                RowKey::Guest { server, vmid } => servers
                    .state(server)
                    .and_then(|s| GuestInfo::find(&s.resources, *vmid)),
                _ => None,
            };
            details_action(key, guest)
        };
        match action {
            Primary::Detail { server, vmid } => self.open_detail(&server, vmid, window, cx),
            Primary::NodeDetail { server, node } => {
                self.open_node_detail(&server, &node, window, cx)
            }
            Primary::Shell { .. } | Primary::Nothing => {}
        }
    }

    /// Enter on a row: see [`primary_action`].
    fn primary(&mut self, key: &RowKey, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() {
            return;
        }
        let primary = {
            let servers = self.servers.read(cx);
            let guest = match key {
                RowKey::Guest { server, vmid } => servers
                    .state(server)
                    .and_then(|s| GuestInfo::find(&s.resources, *vmid)),
                _ => None,
            };
            primary_action(key, guest)
        };
        match primary {
            Primary::Shell { server, node } => {
                self.open_tree_node(&server, &node, window, cx);
            }
            Primary::Detail { server, vmid } => self.open_detail(&server, vmid, window, cx),
            Primary::NodeDetail { server, node } => {
                self.open_node_detail(&server, &node, window, cx)
            }
            Primary::Nothing => {}
        }
    }

    // ---- tree nodes ----

    /// The open session of tree node `node` of server `server`.
    fn tree_index(&self, server: &str, node: &str, cx: &App) -> Option<usize> {
        self.nodes
            .iter()
            .position(|e| e.node.read(cx).origin.is_tree(server, node))
    }

    /// Focuses the node's session, opening it first if it isn't open: at
    /// its SSH address, or waiting for its server's data. With no address
    /// to be had, a notice says how to set one and nothing opens. The
    /// session's index, if there is one.
    fn open_tree_node(
        &mut self,
        server: &str,
        node: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        if let Some(index) = self.tree_index(server, node, cx) {
            self.show_node(index, window, cx);
            return Some(index);
        }
        let (step, label) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(server) else {
                self.show_window_notice("That server was removed.".to_owned(), cx);
                return None;
            };
            let waiting = NodeState::Waiting {
                reason: String::new(),
            };
            let address = ssh_address(&state.config, &state.nodes, node);
            let step = wait_step(&waiting, address, !state.nodes.is_empty());
            (step, state.config.label.clone())
        };
        let origin = NodeOrigin::Tree {
            server: server.to_owned(),
            node: node.to_owned(),
        };
        let session = match step {
            WaitStep::NoAddress => {
                self.show_window_notice(no_address_text(node), cx);
                return None;
            }
            WaitStep::Stay => cx.new(|_| NodeSession::waiting(origin, waiting_text(&label))),
            WaitStep::Open(address) => cx.new(|cx| {
                let mut session = NodeSession::waiting(origin, String::new());
                session.set_address(address, window, cx);
                session
            }),
        };
        self.push_node(session, true, window, cx);
        let index = self.nodes.len() - 1;
        self.rebuild(Some, window, cx);
        self.show_node(index, window, cx);
        self.save_open_nodes(cx);
        Some(index)
    }

    /// Activates the node's first tab and gives it focus.
    fn show_node(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_node(index, window, cx);
        self.focus_active(true, window, cx);
    }

    /// A new tmux window running `pct enter` for `container` on tree node
    /// `node`, opening the node's session first; queued until it attaches.
    fn enter_container(
        &mut self,
        server: &str,
        node: &str,
        container: Container,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.open_tree_node(server, node, window, cx) else {
            return;
        };
        let session = self.nodes[index].node.read(cx);
        // Waiting, connecting, or about to prompt for its host key: the
        // window opens once it attaches.
        let later = session.needs_trust()
            || matches!(
                session.state,
                NodeState::Waiting { .. } | NodeState::Connecting
            );
        if session.state == NodeState::Attached {
            self.open_container(index, &container, cx);
        } else if later {
            self.nodes[index].queued.push(container);
        } else if let Some(message) = self.picker_blocked(index, cx) {
            self.show_notice(index, message, cx);
        }
    }

    /// "Shell (pct enter)" on container `vmid` (its menu item, its
    /// Summary): a window entering it in its node's session. A container
    /// that isn't running is refused.
    fn pct_enter(&mut self, server: &str, vmid: u32, window: &mut Window, cx: &mut Context<Self>) {
        let guest = self.servers.read(cx).state(server).and_then(|s| {
            GuestInfo::find(&s.resources, vmid).map(|g| (g.node.to_owned(), g.container()))
        });
        let Some((node, container)) = guest else {
            return;
        };
        if !self.guest_running(server, vmid, cx) {
            self.show_window_notice(START_GUEST_FIRST.to_owned(), cx);
            return;
        }
        self.enter_container(server, &node, container, window, cx);
    }

    // ---- detail tabs ----

    /// Opens the waiting tree nodes (of server `server`, or all) whose
    /// address is known now; one whose server knows it has none says so,
    /// and the rest say they wait for the server under its current label.
    /// A waiting node whose server was removed is closed.
    fn resolve_waiting(
        &mut self,
        server: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut removed = Vec::new();
        for index in 0..self.nodes.len() {
            let session = self.nodes[index].node.clone();
            let (origin, state) = {
                let n = session.read(cx);
                (n.origin.clone(), n.state.clone())
            };
            let NodeOrigin::Tree { server: id, node } = &origin else {
                continue;
            };
            if server.is_some_and(|s| s != id) || !matches!(state, NodeState::Waiting { .. }) {
                continue;
            }
            let servers = self.servers.read(cx);
            let Some(s) = servers.state(id) else {
                removed.push(index);
                continue;
            };
            let address = ssh_address(&s.config, &s.nodes, node);
            match wait_step(&state, address, !s.nodes.is_empty()) {
                WaitStep::Open(address) => {
                    session.update(cx, |n, cx| n.set_address(address, window, cx))
                }
                WaitStep::NoAddress => {
                    session.update(cx, |n, cx| n.set_waiting_reason(no_address_text(node), cx))
                }
                // Still waiting: under the server's current label (a
                // relabel since); unchanged text changes nothing.
                WaitStep::Stay => {
                    let text = waiting_text(&s.config.label);
                    session.update(cx, |n, cx| n.set_waiting_reason(text, cx))
                }
            }
        }
        for index in removed.into_iter().rev() {
            self.remove_node(index, window, cx);
        }
        self.resolve_waiting_guests(server, window, cx);
    }

    /// "Set SSH address…" for tree node `node` of server `server`.
    fn open_address_form(
        &mut self,
        server: &str,
        node: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((current, derived)) = self.servers.read(cx).address_parts(server, node) else {
            return;
        };
        let view = cx.new(|cx| {
            SshAddressForm::new(node, current.as_deref(), derived.as_deref(), window, cx)
        });
        let events = cx.subscribe_in(&view, window, Self::on_address_event);
        self.picker = None;
        self.menu = None;
        self.overlay = Some(Overlay::SshAddress {
            view,
            server: server.to_owned(),
            node: node.to_owned(),
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    /// Saves the override and reconnects the node, if open, at its new
    /// address.
    fn on_address_event(
        &mut self,
        _: &Entity<SshAddressForm>,
        event: &SshAddressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::SshAddress { server, node, .. }) = &self.overlay else {
            return;
        };
        let (server, node) = (server.clone(), node.clone());
        self.close_overlay(window, cx);
        let SshAddressEvent::Save(address) = event else {
            return;
        };
        self.servers.update(cx, |s, cx| {
            s.set_node_override(&server, &node, address.as_deref(), cx)
        });
        let Some(index) = self.tree_index(&server, &node, cx) else {
            return;
        };
        match self.servers.read(cx).ssh_address(&server, &node) {
            Some(address) => {
                let entry = &mut self.nodes[index];
                entry.prompt_trust = true;
                entry._plain_events = None;
                entry
                    .node
                    .update(cx, |n, cx| n.set_address(address, window, cx));
            }
            // Cleared, with no cluster address: a waiting node says so.
            None => self.nodes[index]
                .node
                .update(cx, |n, cx| n.set_waiting_reason(no_address_text(&node), cx)),
        }
    }

    /// The connect overlay, connecting to `host` at once so its prompt can
    /// confirm the host key. Not over another overlay.
    fn prompt_host_key(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() {
            return;
        }
        self.open_connect(Some(host), window, cx);
        if let Some(Overlay::Connect { view, .. }) = &self.overlay {
            view.update(cx, |view, cx| view.connect_to(host, window, cx));
        }
    }

    // ---- tasks panel ----

    /// ⌘J: expands the tasks panel and focuses it; focuses it if it is
    /// expanded without focus; collapses it if it has focus. Not over an
    /// overlay.
    fn toggle_tasks(&mut self, _: &ToggleTasks, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_servers || self.modal_open() {
            return;
        }
        let handle = self.tasks_panel.focus_handle(cx);
        if self.tasks_expanded && !handle.contains_focused(window, cx) {
            window.focus(&handle, cx);
            return;
        }
        self.set_tasks_expanded(!self.tasks_expanded, window, cx);
    }

    /// Focus leaving the tasks panel (Esc, or collapsing it with focus):
    /// the active tab; with no tab open, the sidebar if shown, else the
    /// empty content area. Never the collapsed strip.
    fn focus_from_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_tabs() && self.sidebar_shown() {
            let handle = self.sidebar.focus_handle(cx);
            window.focus(&handle, cx);
        } else {
            self.focus_active(true, window, cx);
        }
    }

    fn set_tasks_expanded(&mut self, expanded: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_servers || self.modal_open() || expanded == self.tasks_expanded {
            return;
        }
        self.tasks_expanded = expanded;
        self.tasks_panel
            .update(cx, |p, cx| p.set_expanded(expanded, cx));
        if let Some(path) = &self.settings_path {
            save_tasks_expanded(path, expanded);
        }
        let handle = self.tasks_panel.focus_handle(cx);
        if expanded {
            window.focus(&handle, cx);
        } else if handle.contains_focused(window, cx) {
            self.focus_from_tasks(window, cx);
        }
        cx.notify();
    }

    fn on_tasks_event(
        &mut self,
        _: &Entity<TasksPanel>,
        event: &TasksPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TasksPanelEvent::Toggle => self.set_tasks_expanded(!self.tasks_expanded, window, cx),
            TasksPanelEvent::Escape => self.focus_from_tasks(window, cx),
        }
    }

    /// An overlay, the container picker, the action menu or the
    /// changed-certificate prompt is open.
    fn modal_open(&self) -> bool {
        self.overlay.is_some()
            || self.picker.is_some()
            || self.menu.is_some()
            || self.retrust.is_some()
    }

    // ---- action menu ----

    /// The row's action menu at `anchor`, focused. Not over an overlay, and
    /// not for a row that offers nothing.
    fn open_menu(
        &mut self,
        key: RowKey,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some() || self.picker.is_some() || self.retrust.is_some() {
            return;
        }
        let Some((title, items)) = menu_for(&key, self.servers.read(cx)) else {
            return;
        };
        let view = cx.new(|cx| ActionMenu::new(title, items, cx));
        let events = cx.subscribe_in(&view, window, Self::on_menu_event);
        window.focus(&view.focus_handle(cx), cx);
        self.menu = Some(MenuState {
            view,
            key,
            anchor,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    fn on_menu_event(
        &mut self,
        _: &Entity<ActionMenu>,
        event: &ActionMenuEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.menu.as_ref().map(|m| m.key.clone()) else {
            return;
        };
        self.close_menu(window, cx);
        if let ActionMenuEvent::Run(item) = event {
            self.run_menu_item(&key, *item, window, cx);
        }
    }

    /// Closes the menu and gives focus back to the sidebar (or, if it is
    /// gone, the active tab).
    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_none() {
            return;
        }
        self.focus_sidebar_or_active(window, cx);
        cx.notify();
    }

    fn focus_sidebar_or_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar_shown() {
            let handle = self.sidebar.focus_handle(cx);
            window.focus(&handle, cx);
        } else {
            self.focus_active(true, window, cx);
        }
    }

    fn run_menu_item(
        &mut self,
        key: &RowKey,
        item: MenuItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let RowKey::Server(server) = key {
            let action = self
                .servers
                .read(cx)
                .state(server)
                .and_then(|state| server_action(item, state));
            match action {
                Some(action) => self.run_server_action(server, action, window, cx),
                None if item == MenuItem::TrustNewCertificate => self
                    .show_window_notice("The certificate no longer needs trusting.".to_owned(), cx),
                None => {}
            }
            return;
        }
        match (item, key) {
            (MenuItem::OpenDetails, RowKey::Guest { server, vmid }) => {
                self.open_detail(server, *vmid, window, cx)
            }
            (MenuItem::SshToGuest, RowKey::Guest { server, vmid }) => {
                self.ssh_to_guest(server, *vmid, None, window, cx)
            }
            // M3's Enter on a running container.
            (MenuItem::PctEnter, RowKey::Guest { server, vmid }) => {
                self.pct_enter(server, *vmid, window, cx)
            }
            (MenuItem::Power(action), RowKey::Guest { server, vmid }) => {
                let sent = self
                    .servers
                    .update(cx, |s, cx| s.power(server, *vmid, action, cx));
                if let Err(message) = sent {
                    self.show_window_notice(message, cx);
                }
            }
            (MenuItem::StartAndEnter, RowKey::Guest { server, vmid }) => {
                let guest = self.servers.read(cx).state(server).and_then(|s| {
                    GuestInfo::find(&s.resources, *vmid).map(|g| (g.node.to_owned(), g.container()))
                });
                let Some((node, container)) = guest else {
                    return;
                };
                let sent = self
                    .servers
                    .update(cx, |s, cx| s.power(server, *vmid, PowerAction::Start, cx));
                match sent {
                    Ok(()) => self.start_waits.push(StartWait {
                        server: server.clone(),
                        node,
                        container,
                        upid: None,
                    }),
                    Err(message) => self.show_window_notice(message, cx),
                }
            }
            (MenuItem::OpenDetails, RowKey::Node { server, node }) => {
                self.open_node_detail(server, node, window, cx)
            }
            (MenuItem::Shell, RowKey::Node { server, node }) => {
                self.open_tree_node(server, node, window, cx);
            }
            (MenuItem::SetSshAddress, RowKey::Node { server, node }) => {
                self.open_address_form(server, node, window, cx)
            }
            _ => {}
        }
    }

    /// Shows `message` for [`NOTICE_DURATION`], over any node's notice; a
    /// newer one replaces it and restarts the clock.
    fn show_window_notice(&mut self, message: String, cx: &mut Context<Self>) {
        self.notice = Some(message);
        self._notice_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_DURATION).await;
            let _ = this.update(cx, |ws, cx| {
                ws.notice = None;
                ws._notice_timer = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn add_server_view(&self, window: &mut Window, cx: &mut Context<Self>) -> Overlay {
        let servers = self.servers.clone();
        let view = cx.new(|cx| AddServer::new(servers, None, window, cx));
        let subscription = cx.subscribe_in(&view, window, Self::on_add_server_event);
        Overlay::AddServer {
            view,
            _events: subscription,
        }
    }

    fn on_add_server_event(
        &mut self,
        _: &Entity<AddServer>,
        event: &AddServerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            AddServerEvent::Added(_) => {
                // A new server shows the tree, even if it was hidden.
                self.set_sidebar_visible(true, cx);
                self.overlay = None;
                self.last_target = None;
                self.focus_active(true, window, cx);
                cx.notify();
            }
            AddServerEvent::SshOnly => {
                self.overlay = Some(self.connect_view(None, window, cx));
                cx.notify();
            }
            AddServerEvent::Cancel => self.close_overlay(window, cx),
        }
    }

    fn connect_view(
        &self,
        host: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Overlay {
        let settings_path = self.settings_path.clone();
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
            let mut view = ConnectView::new(settings_path, on_connected, window, cx);
            view.set_already_open(already_open);
            view
        });
        if let Some(host) = host {
            view.update(cx, |view, cx| view.set_host(host, window, cx));
        }
        let subscription =
            cx.subscribe_in(&view, window, |ws, _, _: &SwitchToAddServer, window, cx| {
                ws.open_add_server(window, cx);
            });
        let cancelled = cx.subscribe(&view, |ws, _, e: &TrustCancelled, cx| {
            ws.drop_queues_for(&e.host, cx)
        });
        Overlay::Connect {
            view,
            _events: subscription,
            _cancelled: cancelled,
        }
    }

    /// The server registry, for the views that show or act on servers.
    pub fn servers(&self) -> &Entity<Servers> {
        &self.servers
    }

    /// Saves the open nodes (SSH hosts and tree nodes) and detail tabs, in
    /// tab order, for the next launch.
    fn save_open_nodes(&self, cx: &App) {
        if let Some(path) = &self.settings_path {
            save_open_nodes(path, &self.open_entries(cx));
        }
    }

    /// The open nodes and detail tabs as saved, in tab order.
    fn open_entries(&self, cx: &App) -> Vec<settings::OpenNode> {
        let (mut nodes, mut details) = (self.nodes.iter(), self.details.iter());
        let mut node_details = self.node_details.iter();
        self.slots
            .iter()
            .filter_map(|slot| match slot {
                Slot::Node => nodes.next().map(|e| e.node.read(cx).origin.open_node()),
                Slot::Detail => details.next().map(|d| {
                    Restored::Detail {
                        server: d.server.clone(),
                        vmid: d.vmid,
                    }
                    .open_node()
                }),
                Slot::NodeDetail => node_details.next().map(|d| {
                    Restored::NodeDetail {
                        server: d.server.clone(),
                        node: d.node.clone(),
                    }
                    .open_node()
                }),
            })
            .collect()
    }

    /// The tab bar's groups: nodes and detail tabs in the order opened.
    fn tab_groups(&self, cx: &App) -> Vec<TabGroup> {
        let (mut nodes, mut details) = (self.nodes.iter(), self.details.iter());
        let mut node_details = self.node_details.iter();
        self.slots
            .iter()
            .filter_map(|slot| match slot {
                Slot::NodeDetail => node_details.next().map(|d| TabGroup::NodeDetail {
                    server: d.server.clone(),
                    name: d.node.clone(),
                }),
                Slot::Node => nodes.next().map(|entry| {
                    let node = entry.node.read(cx);
                    TabGroup::Node(match &node.state {
                        NodeState::Plain { .. } if node.plain_shell().is_some() => NodeTabs::Plain,
                        NodeState::Plain { .. } | NodeState::Ended { .. } => NodeTabs::Status,
                        _ if !entry.show_windows => NodeTabs::Status,
                        _ => NodeTabs::Windows(
                            node.windows().iter().map(|w| (w.id, w.index)).collect(),
                        ),
                    })
                }),
                Slot::Detail => details.next().map(|d| TabGroup::Detail {
                    server: d.server.clone(),
                    vmid: d.vmid,
                }),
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
        self.order = tab_order(&self.tab_groups(cx));
        self.active = match self.active {
            Some(active) => retarget(&old, &self.order, active, map),
            None => (!self.order.is_empty()).then_some(0),
        };
        self.after_change(window, cx);
    }

    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_tabs() {
            let title = self
                .active_key()
                .map(|key| self.label(&key, cx))
                .unwrap_or_else(|| APP_TITLE.to_owned());
            window.set_window_title(&title);
        }
        self.sync_detail_visibility(cx);
        self.focus_active(false, window, cx);
        cx.notify();
    }

    fn active_key(&self) -> Option<TabKey> {
        self.active.and_then(|i| self.order.get(i).cloned())
    }

    fn activate(&mut self, key: TabKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.order.iter().position(|k| *k == key) {
            self.active = Some(i);
            self.after_change(window, cx);
        }
    }

    fn activate_index(&mut self, i: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(key) = i.and_then(|i| self.order.get(i).cloned()) {
            self.activate(key, window, cx);
        }
    }

    /// The node's first tab.
    fn activate_node(&mut self, node: usize, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.order.iter().position(|k| k.node() == Some(node));
        self.activate_index(first, window, cx);
    }

    fn label(&self, key: &TabKey, cx: &App) -> String {
        let node = match *key {
            TabKey::Detail { ref server, vmid } => {
                return detail_label(self.servers.read(cx), server, vmid);
            }
            TabKey::NodeDetail { ref name, .. } => return name.clone(),
            TabKey::Window { node, .. } | TabKey::Plain { node } | TabKey::Status { node } => {
                self.nodes[node].node.read(cx)
            }
        };
        match *key {
            TabKey::Window { window, .. } => {
                let name = node
                    .windows()
                    .iter()
                    .find(|w| w.id == window)
                    .map(|w| w.name.as_str())
                    .unwrap_or("");
                format!("{}: {name}", node.label())
            }
            TabKey::Plain { .. }
            | TabKey::Status { .. }
            | TabKey::Detail { .. }
            | TabKey::NodeDetail { .. } => node.label().to_owned(),
        }
    }

    /// The SSH connect view, with `host` in its input if given.
    fn open_connect(&mut self, host: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.menu = None;
        match (&self.overlay, host) {
            // Never pull focus off an open host key prompt.
            (Some(Overlay::Connect { view, .. }), None) => view.update(cx, |view, cx| {
                if !view.showing_prompt() {
                    view.focus_input(window, cx);
                }
            }),
            (Some(Overlay::Connect { view, .. }), Some(host)) => {
                view.update(cx, |view, cx| view.set_host(host, window, cx));
            }
            _ => self.overlay = Some(self.connect_view(host, window, cx)),
        }
        self.last_target = None;
        cx.notify();
    }

    /// The add-server form. An open host key prompt keeps the connect view.
    fn open_add_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.menu = None;
        match &self.overlay {
            Some(Overlay::AddServer { view, .. }) => {
                view.update(cx, |view, cx| view.focus_form(window, cx));
            }
            Some(Overlay::Connect { view, .. }) if view.read(cx).showing_prompt() => {}
            _ => self.overlay = Some(self.add_server_view(window, cx)),
        }
        self.last_target = None;
        cx.notify();
    }

    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.full_window() || self.overlay.is_none() {
            return;
        }
        self.overlay = None;
        self.focus_active(true, window, cx);
        cx.notify();
    }

    // ---- actions ----

    /// Tab and pane actions are inert while an overlay is open.
    fn tabs_live(&self) -> bool {
        !self.modal_open() && self.has_tabs()
    }

    /// ⌘⇧N. Not over the container picker or the changed-certificate
    /// prompt (one overlay at a time).
    fn add_server_action(
        &mut self,
        _: &AddServerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker.is_none() && self.retrust.is_none() {
            self.open_add_server(window, cx);
        }
    }

    /// Esc in the connect view with nothing of its own to cancel.
    fn cancel_connect(&mut self, _: &CancelConnect, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
    }

    fn body(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.active_key() {
            Some(TabKey::Window { node, window: id }) => div()
                .relative()
                .size_full()
                .child(self.window_body(node, id, window, cx))
                .children(self.banner(node, cx))
                .into_any_element(),
            Some(TabKey::Plain { node }) => match self.nodes[node].node.read(cx).plain_shell() {
                Some(shell) => shell.into_any_element(),
                None => self.status_body(node, cx),
            },
            Some(TabKey::Status { node }) => self.status_body(node, cx),
            // Cached like a pane: redrawn when the view notifies.
            Some(key @ TabKey::Detail { .. }) => match self.detail(&key) {
                Some(d) => d
                    .view
                    .clone()
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                None => div().size_full().into_any_element(),
            },
            Some(key @ TabKey::NodeDetail { .. }) => match self.node_detail(&key) {
                Some(d) => d
                    .view
                    .clone()
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element(),
                None => div().size_full().into_any_element(),
            },
            None => div().size_full().into_any_element(),
        }
    }

    /// The window's layout under any overlay: the sidebar (if shown) left
    /// of `main`, with the tasks panel below both while a server is
    /// configured. Both are cached: re-rendered only when they notify. The
    /// expanded panel takes at most half the window's height.
    fn frame(
        &self,
        sidebar: Option<Entity<Sidebar>>,
        main: impl IntoElement,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let width = px(self.sidebar_settings.width as f32);
        let handle = sidebar.is_some().then(|| self.sidebar_handle(width, cx));
        let sidebar =
            sidebar.map(|s| s.cached(StyleRefinement::default().flex_none().w(width).h_full()));
        let height = if self.tasks_expanded {
            let half = f32::from(window.viewport_size().height) * 0.5;
            self.tasks_height.min(half).max(STRIP_HEIGHT)
        } else {
            STRIP_HEIGHT
        };
        let tasks = self.has_servers.then(|| {
            self.tasks_panel.clone().cached(
                StyleRefinement::default()
                    .flex_none()
                    .w_full()
                    .h(px(height)),
            )
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children(sidebar)
                    .child(div().flex_1().min_w_0().h_full().child(main))
                    .children(handle),
            )
            .children(tasks)
            .children(
                self.sidebar_drag
                    .is_some()
                    .then(|| self.sidebar_drag_tracker(cx)),
            )
    }

    /// The sidebar's right edge, `width` from the left: a press there
    /// starts a resize.
    fn sidebar_handle(&self, width: Pixels, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("sidebar-resize")
            .absolute()
            .top_0()
            .h_full()
            .left(width - px(SIDEBAR_HANDLE_WIDTH / 2.))
            .w(px(SIDEBAR_HANDLE_WIDTH))
            .cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|ws, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    ws.start_sidebar_drag(e.position.x, cx);
                }),
            )
    }

    /// While resizing the sidebar: follows the pointer anywhere in the
    /// window until the button is released (as [`Self::drag_tracker`]).
    fn sidebar_drag_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                let on_move = this.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let released = e.pressed_button != Some(MouseButton::Left);
                        let _ = on_move
                            .update(cx, |ws, cx| ws.sidebar_drag_to(e.position.x, released, cx));
                    }
                });
                let on_up = this.clone();
                window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                        let _ =
                            on_up.update(cx, |ws, cx| ws.sidebar_drag_to(e.position.x, true, cx));
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The open action menu at its anchor, kept inside the window, over a
    /// transparent backdrop whose press closes it.
    fn menu_layer(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let menu = self.menu.as_ref()?;
        Some(
            div()
                .id("action-menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|ws, _, window, cx| ws.close_menu(window, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|ws, _, window, cx| ws.close_menu(window, cx)),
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

    fn overlay(&self, id: &'static str, height: f32, child: impl IntoElement) -> impl IntoElement {
        div()
            .id(id)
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
                    .h(px(height))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(self.theme.selection)
                    .shadow_lg()
                    .child(child),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .relative()
            .size_full()
            .key_context(WORKSPACE_CONTEXT)
            .on_action(cx.listener(Self::add_server_action))
            .on_action(cx.listener(Self::cancel_connect))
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
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::focus_sidebar))
            .on_action(cx.listener(Self::toggle_tasks))
            .bg(self.theme.background)
            .text_color(self.theme.foreground)
            .text_size(px(14.));

        if self.full_window() {
            return root.children(self.overlay.as_ref().map(Overlay::view));
        }
        let sidebar = self.sidebar_shown().then(|| self.sidebar.clone());
        if !self.has_tabs() {
            let empty = div()
                .track_focus(&self.status_focus)
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(self.theme.ansi[8])
                .child(EMPTY_TEXT)
                .children(self.notice());
            return root
                .child(self.frame(sidebar, empty.relative(), window, cx))
                .children(
                    self.overlay
                        .as_ref()
                        .map(|o| self.overlay("form-overlay", o.height(), o.view())),
                )
                .children(self.menu_layer(cx))
                .children(self.retrust.as_ref().map(|r| r.prompt.clone()));
        }

        let tabs = self
            .order
            .iter()
            .enumerate()
            .map(|(i, key)| {
                let dimmed = match key.node() {
                    Some(node) => !matches!(
                        self.nodes[node].node.read(cx).state,
                        NodeState::Attached | NodeState::Plain { .. }
                    ),
                    None => match self.node_detail(key) {
                        Some(d) => {
                            let data = d.data.read(cx);
                            data.stale || data.gone
                        }
                        None => self.detail(key).is_none_or(|d| {
                            let data = d.data.read(cx);
                            data.stale() || data.gone
                        }),
                    },
                };
                TabView {
                    label: self.label(key, cx),
                    active: self.active == Some(i),
                    dimmed,
                }
            })
            .collect();
        let this = cx.weak_entity();
        let tab_bar = render_tab_bar(tabs, &self.theme, move |i, window, cx| {
            let _ = this.update(cx, |ws, cx| {
                if ws.tabs_live() {
                    ws.activate_index(Some(i), window, cx);
                }
            });
        });

        let content = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(self.body(window, cx))
            .children(self.notice())
            .child(self.sizer(cx))
            .children(self.drag.is_some().then(|| self.drag_tracker(cx)));

        let main = div()
            .size_full()
            .flex()
            .flex_col()
            .child(tab_bar)
            .child(content);
        root.child(self.frame(sidebar, main, window, cx))
            .children(
                self.overlay
                    .as_ref()
                    .map(|o| self.overlay("form-overlay", o.height(), o.view())),
            )
            .children(
                self.picker.as_ref().map(|p| {
                    self.overlay("container-picker-overlay", PICKER_HEIGHT, p.view.clone())
                }),
            )
            .children(self.menu_layer(cx))
            .children(self.retrust.as_ref().map(|r| r.prompt.clone()))
    }
}

/// Starts windows on tmux's active pane: every window on attach
/// (`attached`), else only windows with no focused pane yet, so a choice
/// the user made in a live session stands.
fn seed_focus(
    focused: &mut HashMap<WindowId, PaneId>,
    windows: &[xorp_tmux::Window],
    attached: bool,
) {
    for w in windows {
        if let Some(pane) = w.active_pane
            && (attached || !focused.contains_key(&w.id))
        {
            focused.insert(w.id, pane);
        }
    }
}

/// Where API token secrets live: the login Keychain.
#[cfg(target_os = "macos")]
fn secret_store() -> Arc<dyn proxmox_api::SecretStore> {
    Arc::new(proxmox_api::KeychainSecrets::new())
}

/// Where API token secrets live: memory only, off macOS.
#[cfg(not(target_os = "macos"))]
fn secret_store() -> Arc<dyn proxmox_api::SecretStore> {
    Arc::new(proxmox_api::MemorySecrets::new())
}

/// Writes the sidebar's settings, keeping the rest of the file.
fn save_sidebar(path: &std::path::Path, sidebar: settings::SidebarSettings) {
    let mut settings = match settings::Settings::load(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("xorp: not saving the sidebar: {e}");
            return;
        }
    };
    settings.sidebar = sidebar;
    if let Err(e) = settings.save(path) {
        eprintln!("xorp: could not save {}: {e}", path.display());
    }
}

/// Writes whether the tasks panel is expanded, keeping the rest of the
/// file.
fn save_tasks_expanded(path: &std::path::Path, expanded: bool) {
    let mut settings = match settings::Settings::load(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("xorp: not saving the tasks panel: {e}");
            return;
        }
    };
    settings.tasks_expanded = expanded;
    if let Err(e) = settings.save(path) {
        eprintln!("xorp: could not save {}: {e}", path.display());
    }
}

/// Writes `hosts` as the open nodes, keeping the rest of the file.
fn save_open_nodes(path: &std::path::Path, hosts: &[settings::OpenNode]) {
    // An unreadable file is left alone, not overwritten with defaults.
    let mut settings = match settings::Settings::load(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("xorp: not saving open nodes: {e}");
            return;
        }
    };
    settings.set_open_nodes(hosts);
    if let Err(e) = settings.save(path) {
        eprintln!("xorp: could not save {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests;
