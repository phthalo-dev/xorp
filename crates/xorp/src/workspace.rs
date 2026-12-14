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

struct NodeEntry {
    node: Entity<NodeSession>,
    /// Containers to enter (a tmux window each) once the node is attached.
    queued: Vec<Container>,
    /// Opened by the user, not restored: if its first connect stops at the
    /// host key, the connect overlay prompts for it at once.
    prompt_trust: bool,
    /// The focused pane of each window, once one was chosen.
    focused: HashMap<WindowId, PaneId>,
    /// Every pane's window and rect as last seen, kept past its removal
    /// from the layout until `PaneClosed`, so focus can fall back to the
    /// pane nearest the closed one.
    rects: HashMap<PaneId, (WindowId, Rect)>,
    /// False once the session ended, until the next attach: the old windows
    /// are dead, so the node shows its status tab instead.
    show_windows: bool,
    /// tmux's message for a command that failed, shown over the node's tabs
    /// until `_notice_timer` clears it.
    notice: Option<String>,
    _notice_timer: Option<Task<()>>,
    _events: Subscription,
    _observe: Subscription,
    _plain_events: Option<Subscription>,
}

/// A guest's detail tab.
struct DetailEntry {
    server: String,
    vmid: u32,
    data: Entity<DetailData>,
    view: Entity<GuestDetail>,
    /// Its dot and staleness dim the tab: re-render on its changes.
    _observe: Subscription,
    /// Its SSH, "Log in as…" and "Set SSH address…".
    _events: Subscription,
}

impl DetailEntry {
    fn key(&self) -> TabKey {
        TabKey::Detail {
            server: self.server.clone(),
            vmid: self.vmid,
        }
    }

    fn is(&self, server: &str, vmid: u32) -> bool {
        self.server == server && self.vmid == vmid
    }
}

/// A node's detail tab.
struct NodeDetailEntry {
    server: String,
    node: String,
    data: Entity<NodeData>,
    view: Entity<NodeDetail>,
    /// Its staleness and goneness dim the tab: re-render on its changes.
    _observe: Subscription,
    /// A guest clicked in a who list.
    _events: Subscription,
}

impl NodeDetailEntry {
    fn key(&self) -> TabKey {
        TabKey::NodeDetail {
            server: self.server.clone(),
            name: self.node.clone(),
        }
    }

    fn is(&self, server: &str, node: &str) -> bool {
        self.server == server && self.node == node
    }
}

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

/// A guest's one-shot status, addresses and config fetch.
struct GuestFetch {
    sent: Instant,
    task: Option<Task<()>>,
}

/// What a one-shot fetch found: the guest's kind, status, live addresses
/// and config entries.
type Fetched = (
    proxmox_api::GuestKind,
    Option<proxmox_api::GuestStatus>,
    Option<Result<Vec<proxmox_api::GuestInterface>, AddrFailure>>,
    Option<proxmox_api::GuestConfig>,
);

/// What a fetch found, as the Summary's address line would show it; `None`
/// for a guest not known to run (its config's addresses can't answer).
fn fetched_state(fetched: &Fetched) -> Option<AddrState> {
    let (kind, status, live, config) = fetched;
    if status.as_ref().is_none_or(|s| s.status != "running") {
        return None;
    }
    let config = config
        .as_ref()
        .map(|c| config_addrs(*kind, &c.entries))
        .unwrap_or_default();
    let agent = status.as_ref().is_some_and(|s| s.agent);
    Some(addr_state(*kind, true, agent, live.as_ref(), &config))
}

/// The addresses SSH may try, ranked, from what a fetch found: none for a
/// guest that isn't running.
fn fetched_ranked(fetched: &Fetched) -> Vec<GuestAddr> {
    match fetched_state(fetched) {
        Some(AddrState::Addrs(addrs)) => addrs,
        _ => Vec::new(),
    }
}

/// The window notice for server `label` refusing its certificate, saying
/// where to go next.
fn cert_problem_notice(label: &str, problem: &CertProblem) -> String {
    match problem {
        CertProblem::Mismatch { .. } => format!(
            "{label}: certificate changed. Use Trust new certificate… in the server's menu."
        ),
        CertProblem::Untrusted { .. } => {
            format!("{label}: certificate not trusted. Use Edit… in the server's menu to check it.")
        }
    }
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

/// The changed-certificate prompt for server `server`, showing `presented`:
/// the only fingerprint Trust can pin.
struct RetrustPrompt {
    prompt: Entity<HostKeyPrompt>,
    server: String,
    presented: Fingerprint,
    _events: Subscription,
}

/// The open action menu, for the row `key`, anchored at `anchor` (window
/// coordinates).
struct MenuState {
    view: Entity<ActionMenu>,
    key: RowKey,
    anchor: Point<Pixels>,
    _events: Subscription,
}

/// The open container picker and the node it lists.
struct PickerState {
    view: Entity<ContainerPicker>,
    node: usize,
    _events: Subscription,
}

/// A divider drag in progress: sizes come from the total pointer travel
/// since the press, applied to the divider as tmux last laid it out then.
struct DividerDrag {
    node: usize,
    divider: Divider,
    start: Point<Pixels>,
    cell: CellMetrics,
    throttle: ResizeThrottle,
    /// Sends the size the throttle held back once a paused drag's interval
    /// is up; dropped (cancelled) on the next send or on release.
    trailing: Option<Task<()>>,
}

fn resize_cursor(divider: &Divider) -> CursorStyle {
    if divider.vertical {
        CursorStyle::ResizeLeftRight
    } else {
        CursorStyle::ResizeUpDown
    }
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
    fn push_node_detail(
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

    fn on_node_detail_event(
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
    fn close_node_detail(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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
    fn node_detail(&self, key: &TabKey) -> Option<&NodeDetailEntry> {
        let TabKey::NodeDetail { server, name } = key else {
            return None;
        };
        self.node_details.iter().find(|d| d.is(server, name))
    }

    // ---- guest sessions ----

    /// The SSH session to guest `vmid` of server `server`.
    fn guest_index(&self, server: &str, vmid: u32, cx: &App) -> Option<usize> {
        self.nodes
            .iter()
            .position(|e| e.node.read(cx).origin.is_guest(server, vmid))
    }

    /// Whether guest `vmid` of server `server` runs: by its detail tab if
    /// one is open (the newer of its status and the resources list), else
    /// by the resources list.
    fn guest_running(&self, server: &str, vmid: u32, cx: &App) -> bool {
        match self.details.iter().find(|d| d.is(server, vmid)) {
            Some(d) => d.data.read(cx).running(),
            None => self.servers.read(cx).state(server).is_some_and(|s| {
                GuestInfo::find(&s.resources, vmid).is_some_and(|g| g.status == "running")
            }),
        }
    }

    /// SSH to the guest (its menu item, its Summary): focuses its session,
    /// opening it first if it isn't open. The address: its override, else
    /// `clicked` (for this connect only: never saved), else its ranked
    /// addresses, falling through to the next on a network failure. The
    /// user: its "Log in as…", else root. A guest that isn't running is
    /// refused.
    pub fn ssh_to_guest(
        &mut self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (running, name) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(server) else {
                self.show_window_notice("That server was removed.".to_owned(), cx);
                return;
            };
            let info = GuestInfo::find(&state.resources, vmid);
            let running = self.guest_running(server, vmid, cx);
            (running, guest_name(info.and_then(|g| g.name), vmid))
        };
        if !running {
            self.show_window_notice(START_GUEST_FIRST.to_owned(), cx);
            return;
        }
        if let Some(index) = self.guest_index(server, vmid, cx) {
            let session = self.nodes[index].node.read(cx);
            let idle =
                session.state.can_reconnect() || matches!(session.state, NodeState::Waiting { .. });
            if session.needs_trust() {
                self.reconnect_node(index, window, cx);
            } else if idle {
                self.nodes[index].prompt_trust = true;
                self.connect_guest(index, clicked, true, window, cx);
            }
            self.show_node(index, window, cx);
            return;
        }
        let origin = NodeOrigin::Guest {
            server: server.to_owned(),
            vmid,
        };
        let reason = guest_waiting_text(&name);
        let session = cx.new(|_| NodeSession::guest_waiting(origin, name, reason));
        self.push_node(session, true, window, cx);
        let index = self.nodes.len() - 1;
        self.rebuild(Some, window, cx);
        self.show_node(index, window, cx);
        self.save_open_nodes(cx);
        self.connect_guest(index, clicked, true, window, cx);
    }

    /// The hosts to try for guest `vmid` now, from its override or its
    /// detail tab's addresses, as its user; empty when neither gives one.
    fn guest_hosts_now(
        &self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        ranked: Option<&[GuestAddr]>,
        cx: &App,
    ) -> Vec<GuestHost> {
        let Some(state) = self.servers.read(cx).state(server) else {
            return Vec::new();
        };
        let address = state
            .config
            .guests
            .get(&vmid)
            .and_then(|g| g.address.as_deref());
        let tab = || {
            self.details
                .iter()
                .find(|d| d.is(server, vmid))
                .map(|d| match d.data.read(cx).addrs() {
                    AddrState::Addrs(addrs) => addrs,
                    _ => Vec::new(),
                })
                .unwrap_or_default()
        };
        let ranked = ranked.map_or_else(tab, <[GuestAddr]>::to_vec);
        // A clicked address with nothing else known is still somewhere to
        // go.
        let candidates = ssh_candidates(address, clicked, &ranked);
        guest_hosts(state.config.guest_user(vmid), &candidates)
    }

    /// Opens guest session `index` at its addresses known now; with none,
    /// it waits and the server is asked for them (at once if `now`, else
    /// at most every [`GUEST_FETCH_EVERY`]).
    fn connect_guest(
        &mut self,
        index: usize,
        clicked: Option<IpAddr>,
        now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.nodes[index].node.clone();
        let NodeOrigin::Guest { server, vmid } = session.read(cx).origin.clone() else {
            return;
        };
        let hosts = self.guest_hosts_now(&server, vmid, clicked, None, cx);
        if hosts.is_empty() {
            let name = session.read(cx).label();
            session.update(cx, |n, cx| {
                n.wait_for_address(guest_waiting_text(&name), cx)
            });
            self.fetch_guest(&server, vmid, clicked, now, window, cx);
        } else {
            session.update(cx, |n, cx| n.set_guest_hosts(hosts, window, cx));
        }
    }

    /// One status, addresses and config request for guest `vmid`, on
    /// tokio, for its waiting session; none while one is in flight, or
    /// (unless `now`) one was sent in the last [`GUEST_FETCH_EVERY`]. Needs
    /// the server's client and the guest's node.
    fn fetch_guest(
        &mut self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = (server.to_owned(), vmid);
        let at = cx.background_executor().now();
        if let Some(fetch) = self.guest_fetches.get(&key)
            && (fetch.task.is_some() || (!now && at < fetch.sent + GUEST_FETCH_EVERY))
        {
            return;
        }
        let target = {
            let servers = self.servers.read(cx);
            let guest = servers
                .state(server)
                .and_then(|s| GuestInfo::find(&s.resources, vmid))
                .map(|g| (g.kind, g.node.to_owned()));
            servers.client_for(server).zip(guest)
        };
        let Some(((client, _), (kind, node))) = target else {
            return;
        };
        let work = servers::on_tokio(async move {
            let status = client.guest_status(&node, kind, vmid).await.ok();
            let running = status.as_ref().is_some_and(|s| s.status == "running");
            let agent = status.as_ref().is_some_and(|s| s.agent);
            let live = if running && (kind == proxmox_api::GuestKind::Lxc || agent) {
                Some(
                    client
                        .guest_interfaces(&node, kind, vmid)
                        .await
                        .map_err(|e| AddrFailure::of(&e)),
                )
            } else {
                None
            };
            let config = client.guest_config(&node, kind, vmid).await.ok();
            (kind, status, live, config)
        });
        let server_id = server.to_owned();
        let task = cx.spawn_in(window, async move |ws, cx| {
            let fetched = work.await;
            let _ = ws.update_in(cx, |ws, window, cx| {
                ws.guest_fetched(&server_id, vmid, clicked, fetched, window, cx)
            });
        });
        self.guest_fetches.insert(
            key,
            GuestFetch {
                sent: at,
                task: Some(task),
            },
        );
    }

    /// A one-shot fetch answered: guest `vmid`'s session, if it still
    /// waits, opens at what it found.
    fn guest_fetched(
        &mut self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        fetched: Option<Fetched>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(fetch) = self.guest_fetches.get_mut(&(server.to_owned(), vmid)) {
            fetch.task = None;
        }
        let Some(index) = self.guest_index(server, vmid, cx) else {
            return;
        };
        let session = self.nodes[index].node.clone();
        if !matches!(session.read(cx).state, NodeState::Waiting { .. }) {
            return;
        }
        let ranked = fetched.as_ref().map(fetched_ranked).unwrap_or_default();
        let hosts = self.guest_hosts_now(server, vmid, clicked, Some(&ranked), cx);
        if !hosts.is_empty() {
            session.update(cx, |n, cx| n.set_guest_hosts(hosts, window, cx));
        } else if let Some(AddrState::Forbidden(text)) = fetched.as_ref().and_then(fetched_state) {
            // Asking again won't help until the token's permissions change.
            session.update(cx, |n, cx| n.stop_waiting(text, cx));
        }
    }

    /// Opens the waiting guest sessions (of server `server`, or all) whose
    /// addresses are known now, asking the server for them otherwise; each
    /// is labelled with its guest's current name. One whose server was
    /// removed is closed.
    fn resolve_waiting_guests(
        &mut self,
        server: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut removed = Vec::new();
        for index in 0..self.nodes.len() {
            let session = self.nodes[index].node.clone();
            let (origin, waiting) = {
                let n = session.read(cx);
                (
                    n.origin.clone(),
                    matches!(n.state, NodeState::Waiting { .. }),
                )
            };
            let NodeOrigin::Guest { server: id, vmid } = &origin else {
                continue;
            };
            if server.is_some_and(|s| s != id) {
                continue;
            }
            let Some(name) = self.servers.read(cx).state(id).map(|s| {
                let guest = GuestInfo::find(&s.resources, *vmid);
                guest_name(guest.and_then(|g| g.name), *vmid)
            }) else {
                if waiting {
                    removed.push(index);
                }
                continue;
            };
            session.update(cx, |n, cx| n.set_name(name.clone(), cx));
            if !waiting {
                continue;
            }
            session.update(cx, |n, cx| {
                n.set_waiting_reason(guest_waiting_text(&name), cx)
            });
            // A stopped guest is waited for until it runs.
            if self.guest_running(id, *vmid, cx) {
                self.connect_guest(index, None, false, window, cx);
            }
        }
        for index in removed.into_iter().rev() {
            self.remove_node(index, window, cx);
        }
    }

    /// The tree's session glyphs: the guests with an SSH session open.
    fn sync_guest_sessions(&self, cx: &mut Context<Self>) {
        let mut sessions: HashMap<String, HashSet<u32>> = HashMap::new();
        for entry in &self.nodes {
            if let NodeOrigin::Guest { server, vmid } = &entry.node.read(cx).origin {
                sessions.entry(server.clone()).or_default().insert(*vmid);
            }
        }
        self.sidebar
            .update(cx, |s, cx| s.set_sessions(sessions, cx));
    }

    /// A guest detail tab's request.
    fn on_detail_event(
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

    /// Why the Summary's SSH opens nothing: no session for the guest yet,
    /// no address clicked, overridden or known, and the tab's address line
    /// says none will come (no agent, none found, stopped, refused). Its
    /// why-line. `None` (go ahead) otherwise, and while addresses load.
    fn detail_ssh_refusal(
        &self,
        server: &str,
        vmid: u32,
        clicked: Option<IpAddr>,
        cx: &App,
    ) -> Option<String> {
        if clicked.is_some()
            || self.guest_index(server, vmid, cx).is_some()
            || !self
                .guest_hosts_now(server, vmid, None, None, cx)
                .is_empty()
        {
            return None;
        }
        let state = self
            .details
            .iter()
            .find(|d| d.is(server, vmid))?
            .data
            .read(cx)
            .addrs();
        match state {
            AddrState::NoAgent
            | AddrState::NoneFound
            | AddrState::Stopped
            | AddrState::Forbidden(_) => why_line(&state).map(str::to_owned),
            AddrState::Addrs(_) | AddrState::Loading => None,
        }
    }

    /// "Change user…" on guest session `index`: its "Log in as…" form.
    fn change_user(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let origin = match self.nodes.get(index) {
            Some(entry) => entry.node.read(cx).origin.clone(),
            None => return,
        };
        if let NodeOrigin::Guest { server, vmid } = origin {
            self.open_guest_form(&server, vmid, true, window, cx);
        }
    }

    /// Guest `vmid`'s "Log in as…" (`user`) or "Set SSH address…" form.
    fn open_guest_form(
        &mut self,
        server: &str,
        vmid: u32,
        user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() {
            return;
        }
        let (name, current) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(server) else {
                return;
            };
            let guest = state.config.guests.get(&vmid);
            let current = match user {
                true => guest.and_then(|g| g.user.clone()),
                false => guest.and_then(|g| g.address.clone()),
            };
            let name = GuestInfo::find(&state.resources, vmid).and_then(|g| g.name);
            (guest_name(name, vmid), current)
        };
        let view = cx.new(|cx| match user {
            true => SshAddressForm::guest_user(&name, current.as_deref(), window, cx),
            false => SshAddressForm::guest_address(&name, current.as_deref(), window, cx),
        });
        let events = cx.subscribe_in(&view, window, Self::on_guest_form_event);
        self.picker = None;
        self.menu = None;
        self.overlay = Some(Overlay::GuestSsh {
            view,
            server: server.to_owned(),
            vmid,
            user,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    /// Saves the guest's user or address; its session, if open and not
    /// live, connects again with it.
    fn on_guest_form_event(
        &mut self,
        _: &Entity<SshAddressForm>,
        event: &SshAddressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::GuestSsh {
            server, vmid, user, ..
        }) = &self.overlay
        else {
            return;
        };
        let (server, vmid, user) = (server.clone(), *vmid, *user);
        self.close_overlay(window, cx);
        let SshAddressEvent::Save(value) = event else {
            return;
        };
        let Some(mut settings) = self
            .servers
            .read(cx)
            .state(&server)
            .map(|s| s.config.guests.get(&vmid).cloned().unwrap_or_default())
        else {
            return;
        };
        match user {
            true => settings.user = value.clone(),
            false => settings.address = value.clone(),
        }
        self.servers.update(cx, |s, cx| {
            s.set_guest_settings(&server, vmid, settings, cx)
        });
        if let Some(index) = self.guest_index(&server, vmid, cx) {
            let state = self.nodes[index].node.read(cx).state.clone();
            if state.can_reconnect() || matches!(state, NodeState::Waiting { .. }) {
                self.nodes[index].prompt_trust = true;
                self.connect_guest(index, None, true, window, cx);
            }
        }
    }

    /// Adds guest `vmid`'s detail tab after the others, hidden. Its kind
    /// and node come from the server's resources if known; otherwise its
    /// data reads them once they arrive. Tabs are not rebuilt.
    fn push_detail(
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
    fn close_detail(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    /// Shows the active detail or node tab's data (polling) and hides
    /// every other one's; none while the window is hidden.
    fn sync_detail_visibility(&mut self, cx: &mut Context<Self>) {
        let active = self.active_key();
        for entry in &self.details {
            let visible = self.window_visible && active.as_ref() == Some(&entry.key());
            entry.data.update(cx, |d, cx| d.set_visible(visible, cx));
        }
        for entry in &self.node_details {
            let visible = self.window_visible && active.as_ref() == Some(&entry.key());
            entry.data.update(cx, |d, cx| d.set_visible(visible, cx));
        }
    }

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

    fn on_servers_event(
        &mut self,
        servers: &Entity<Servers>,
        event: &ServersEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ServersEvent::ActionFailed {
                server,
                vmid,
                message,
            } => {
                let failed = TaskOutcome::Failed(message.clone());
                start_finished(&mut self.start_waits, server, None, Some(*vmid), &failed);
                self.show_window_notice(message.clone(), cx)
            }
            // Say how it ended; read the tree and task list again at once
            // (its guest, if pending, settles on that resources answer).
            ServersEvent::TaskFinished {
                server,
                upid,
                outcome,
            } => {
                let title = servers.read(cx).task_title(server, upid);
                self.show_window_notice(finish_notice(&title, outcome), cx);
                servers.update(cx, |s, cx| {
                    s.poll_now(server, PollKind::Resources, cx);
                    s.poll_now(server, PollKind::Tasks, cx);
                });
                // "Start and enter": its Start task.
                let vmid = servers
                    .read(cx)
                    .state(server)
                    .and_then(|s| s.tracked.iter().find(|t| t.upid == *upid))
                    .and_then(|t| t.vmid)
                    .or_else(|| upid.id().and_then(|id| id.parse().ok()));
                let start = upid.kind().is_none_or(|kind| kind == "vzstart");
                if start
                    && let Some(wait) =
                        start_finished(&mut self.start_waits, server, Some(upid), vmid, outcome)
                {
                    self.enter_container(&wait.server, &wait.node, wait.container, window, cx);
                }
            }
            ServersEvent::ActionStarted { server, vmid, upid } => {
                start_begun(&mut self.start_waits, server, *vmid, upid)
            }
            ServersEvent::Reset(server) => forget_waits(&mut self.start_waits, server),
            ServersEvent::Changed(server) => {
                let fine = servers.read(cx).state(server).is_none_or(|s| {
                    s.cert_problem.is_none() && !s.connecting && s.error().is_none()
                });
                if fine {
                    self.cert_notified.remove(server);
                }
                // A detail tab's label follows its guest's name.
                if self.details.iter().any(|d| d.server == *server) {
                    if let Some(key) = self.active_key().filter(|k| self.detail(k).is_some()) {
                        let title = self.label(&key, cx);
                        window.set_window_title(&title);
                    }
                    cx.notify();
                }
                self.resolve_waiting(Some(server), window, cx)
            }
            ServersEvent::CertProblem(server, problem) => {
                if self.cert_notified.get(server) == Some(problem) {
                    return;
                }
                self.cert_notified.insert(server.clone(), problem.clone());
                let label = servers
                    .read(cx)
                    .state(server)
                    .map(|s| s.config.label.clone())
                    .unwrap_or_default();
                self.show_window_notice(cert_problem_notice(&label, problem), cx);
            }
        }
    }

    // ---- server management ----

    fn run_server_action(
        &mut self,
        server: &str,
        action: ServerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ServerAction::Edit(config) => self.open_edit_server(config, window, cx),
            ServerAction::TrustNew {
                host,
                expected,
                presented,
            } => self.open_retrust(server, &host, expected, presented, window, cx),
            ServerAction::Remove => self.remove_server(server, window, cx),
        }
    }

    /// The add-server form editing `config`, prefilled. Not while a
    /// re-trust check for it is running: its answer would race the edit.
    fn open_edit_server(
        &mut self,
        config: ServerConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .retrust_check
            .as_ref()
            .is_some_and(|(id, _)| *id == config.id)
        {
            let label = &config.label;
            self.show_window_notice(
                format!("Still checking the new certificate of {label}. Edit it once that's done."),
                cx,
            );
            return;
        }
        self.picker = None;
        self.menu = None;
        let servers = self.servers.clone();
        let view = cx.new(|cx| AddServer::new(servers, Some(config), window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_add_server_event);
        self.overlay = Some(Overlay::AddServer {
            view,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    /// The changed-certificate prompt: `expected` on record, `presented`
    /// now. Trust pins only `presented`, and only after a probe pinned to
    /// it succeeds.
    fn open_retrust(
        &mut self,
        server: &str,
        host: &str,
        expected: Fingerprint,
        presented: Fingerprint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some() || self.picker.is_some() {
            return;
        }
        self.menu = None;
        let prompt = cx.new(|cx| {
            HostKeyPrompt::changed_certificate(
                host,
                &expected.to_string(),
                &presented.to_string(),
                cx,
            )
        });
        let events = cx.subscribe_in(&prompt, window, Self::on_retrust_answer);
        window.focus(&prompt.focus_handle(cx), cx);
        self.retrust = Some(RetrustPrompt {
            prompt,
            server: server.to_owned(),
            presented,
            _events: events,
        });
        self.last_target = None;
        cx.notify();
    }

    fn on_retrust_answer(
        &mut self,
        _: &Entity<HostKeyPrompt>,
        event: &PromptEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(retrust) = self.retrust.take() else {
            return;
        };
        self.focus_sidebar_or_active(window, cx);
        if *event == PromptEvent::Trust {
            self.check_new_certificate(retrust.server, retrust.presented, cx);
        }
        cx.notify();
    }

    /// Probes server `server` pinned to `presented` (its stored secret read
    /// off the UI thread, the request on tokio); pins `presented` only if
    /// that succeeds.
    fn check_new_certificate(
        &mut self,
        server: String,
        presented: Fingerprint,
        cx: &mut Context<Self>,
    ) {
        let (config, secrets) = {
            let servers = self.servers.read(cx);
            let Some(state) = servers.state(&server) else {
                return;
            };
            (state.config.clone(), servers.secrets())
        };
        let label = config.label.clone();
        self.show_window_notice(format!("Checking the new certificate of {label}…"), cx);
        let account = config.id.clone();
        let read = cx.background_spawn(async move { secrets.get(&account) });
        let endpoint = config.endpoint();
        let check_id = server.clone();
        let check = cx.spawn(async move |this, cx| {
            let probed = match read.await {
                Ok(Some(secret)) => {
                    servers::probe(endpoint.clone(), secret, CertTrust::Pinned(presented))
                        .await
                        .map(|(_version, observed)| observed)
                        .map_err(|e| e.message())
                }
                Ok(None) => Err(ServerError::NoSecret { label }.message()),
                Err(error) => Err(ServerError::Secret { label, error }.message()),
            };
            let _ = this.update(cx, |ws, cx| {
                ws.retrust_check = None;
                ws.finish_retrust(&server, &endpoint, presented, probed, cx)
            });
        });
        self.retrust_check = Some((check_id, check));
    }

    fn finish_retrust(
        &mut self,
        server: &str,
        endpoint: &proxmox_api::Endpoint,
        presented: Fingerprint,
        probed: Result<proxmox_api::tls::ObservedTrust, String>,
        cx: &mut Context<Self>,
    ) {
        let label = {
            let current = self.servers.read(cx).state(server).map(|s| &s.config);
            if !retrust_applies(current, endpoint) {
                return;
            }
            current.map(|c| c.label.clone()).unwrap_or_default()
        };
        match retrust_pin(presented, probed) {
            Ok(fp) => {
                self.servers
                    .update(cx, |s, cx| s.trust_presented(server, fp, cx));
                self.show_window_notice(format!("Trusted the new certificate of {label}."), cx);
            }
            Err(message) => self.show_window_notice(message, cx),
        }
    }

    /// Removes server `server` (already confirmed): its tree rows go with
    /// it; its tree nodes still waiting close, those with a shell stay open
    /// as SSH-only nodes at their current address; its start waits are
    /// dropped. Its Keychain secret and settings entry are deleted.
    fn remove_server(&mut self, server: &str, window: &mut Window, cx: &mut Context<Self>) {
        let plan = removal_plan(
            self.nodes.iter().map(|e| {
                let n = e.node.read(cx);
                (&n.origin, &n.state, n.host.as_str())
            }),
            server,
        );
        for (entry, step) in self.nodes.iter().zip(&plan) {
            if let Removal::Ssh(host) = step {
                let host = host.clone();
                entry.node.update(cx, |n, cx| {
                    n.become_ssh(host);
                    cx.notify();
                });
            }
        }
        // Its start waits go on `ServersEvent::Reset`.
        let closed: Vec<usize> = (0..plan.len())
            .filter(|&i| plan[i] == Removal::Close)
            .collect();
        for index in closed.into_iter().rev() {
            self.remove_node(index, window, cx);
        }
        self.sync_guest_sessions(cx);
        // Its guests' detail tabs close with it.
        let details: Vec<usize> = (0..self.details.len())
            .filter(|&i| self.details[i].server == server)
            .collect();
        for index in details.into_iter().rev() {
            self.close_detail(index, window, cx);
        }
        // And its nodes' tabs.
        let node_details: Vec<usize> = (0..self.node_details.len())
            .filter(|&i| self.node_details[i].server == server)
            .collect();
        for index in node_details.into_iter().rev() {
            self.close_node_detail(index, window, cx);
        }
        self.servers.update(cx, |s, cx| s.remove(server, cx));
        if self.has_tabs() {
            // Converted nodes are labelled by their host now.
            self.rebuild(Some, window, cx);
        }
        self.save_open_nodes(cx);
        cx.notify();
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

    /// The host key prompt for `host` was cancelled: the containers queued
    /// on the node it was for won't open.
    fn drop_queues_for(&mut self, host: &str, cx: &mut Context<Self>) {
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

    fn add_node(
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
    fn push_node(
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

    /// If SSH host `host` is already open: closes the overlay, focuses the
    /// node's first tab and returns `true`. A tree node at that address is
    /// another session, and a node waiting on its host key does not count,
    /// so the connect view goes on to connect (and prompt) for it.
    fn focus_host(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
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
    fn remove_node(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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
    fn after_last_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    fn show_notice(&mut self, index: usize, message: String, cx: &mut Context<Self>) {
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
    fn remember_rects(&mut self, index: usize, cx: &App) {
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
    fn pane_closed(&mut self, index: usize, pane: PaneId, cx: &App) {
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

    fn on_state_changed(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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
        self.open_connect(Some(host), window, cx);
    }

    // ---- tabs ----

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

    /// The detail tab `key` stands for, if it is one.
    fn detail(&self, key: &TabKey) -> Option<&DetailEntry> {
        let TabKey::Detail { server, vmid } = key else {
            return None;
        };
        self.details.iter().find(|d| d.is(server, *vmid))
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

    /// Where keyboard focus belongs; `None` while an overlay is open (it
    /// keeps its own). With no tab, the empty content area.
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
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

    /// ⌘⇧E: the container picker for the active tab's node. A tmux node
    /// lists its containers (`pct list`, off the UI thread); a plain shell
    /// or a node without a live link says why there is nothing to list.
    fn container_shell(&mut self, _: &ContainerShell, window: &mut Window, cx: &mut Context<Self>) {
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
    fn picker_blocked(&self, node: usize, cx: &App) -> Option<String> {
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

    fn on_picker_event(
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
    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus_active(true, window, cx);
            cx.notify();
        }
    }

    /// A new tmux window running `pct enter`. `NewWindow` then activates
    /// its tab and focuses its pane.
    fn open_container(&mut self, node: usize, container: &Container, cx: &mut Context<Self>) {
        if let Some(entry) = self.nodes.get(node) {
            entry.node.update(cx, |node, _| {
                node.new_window(Some(&container.window_name()), Some(&container.command()))
            });
        }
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
    fn active_pane(&self, cx: &App) -> Option<(usize, WindowId, PaneId)> {
        let TabKey::Window { node, window } = self.active_key().filter(|_| self.tabs_live())?
        else {
            return None;
        };
        let (pane, _) = self.focused_pane(node, window, cx)?;
        Some((node, window, pane))
    }

    /// ⌘D (`horizontal`: side by side) and ⌘⇧D: tmux splits the focused
    /// pane; `NewPane` then focuses the new one. Nothing on a plain shell.
    fn split(&mut self, horizontal: bool, cx: &mut Context<Self>) {
        if let Some((node, _, pane)) = self.active_pane(cx) {
            self.nodes[node]
                .node
                .update(cx, |node, _| node.split(pane, horizontal));
        }
    }

    /// ⌘⌥arrows: focus the neighboring pane; nothing at the window's edge.
    fn focus_dir(&mut self, dir: Direction, window: &mut Window, cx: &mut Context<Self>) {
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
    fn focus_pane(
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

    fn start_drag(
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
    fn drag_to(&mut self, at: Point<Pixels>, released: bool, cx: &mut Context<Self>) {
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
    fn flush_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.drag else {
            return;
        };
        drag.trailing = None;
        let send = drag.throttle.flush(Instant::now());
        let (node, divider) = (drag.node, drag.divider);
        self.send_resize(node, divider, send, cx);
    }

    fn send_resize(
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

    fn reconnect(&mut self, _: &Reconnect, window: &mut Window, cx: &mut Context<Self>) {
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
    fn reconnect_node(&mut self, node: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    /// A tmux window's body: each pane at its layout rect, a 1px line in
    /// each divider's gap. In a split window the focused pane is outlined
    /// and the others veiled.
    fn window_body(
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
    fn drag_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement {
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
    fn notice(&self) -> Option<gpui::AnyElement> {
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
    fn status_body(&self, node: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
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
mod tests {
    use super::*;

    fn win(id: u32, active: Option<u32>) -> xorp_tmux::Window {
        xorp_tmux::Window {
            id: WindowId(id),
            index: id,
            name: String::new(),
            layout: xorp_tmux::parse_layout("8205,80x24,0,0{40x24,0,0,1,39x24,41,0,2}").unwrap(),
            active_pane: active.map(PaneId),
        }
    }

    #[test]
    fn focus_starts_on_tmux_active_pane() {
        let mut focused = HashMap::new();
        // Attach: every window starts on tmux's active pane.
        seed_focus(&mut focused, &[win(0, Some(2)), win(1, None)], true);
        assert_eq!(focused, HashMap::from([(WindowId(0), PaneId(2))]));
        // Live: the user's choice stands; a new window gets tmux's.
        focused.insert(WindowId(0), PaneId(1));
        seed_focus(&mut focused, &[win(0, Some(2)), win(3, Some(1))], false);
        assert_eq!(
            focused,
            HashMap::from([(WindowId(0), PaneId(1)), (WindowId(3), PaneId(1))])
        );
        // Reattach: tmux's active pane again.
        seed_focus(&mut focused, &[win(0, Some(2))], true);
        assert_eq!(focused[&WindowId(0)], PaneId(2));
    }

    #[test]
    fn closing_node_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xorp").join("settings.json");
        let mut s = settings::Settings::default();
        s.push_recent("pve3");
        s.save(&path).unwrap();

        let ssh = |h: &str| settings::OpenNode::Ssh(h.to_string());
        let mut open = vec![ssh("pve1"), ssh("pve2"), ssh("pve3")];
        save_open_nodes(&path, &open);
        assert_eq!(settings::Settings::load(&path).unwrap().open_nodes, open);

        // ⌘W on pve2's tab: the list follows the nodes left, in tab order.
        open.remove(1);
        save_open_nodes(&path, &open);
        let loaded = settings::Settings::load(&path).unwrap();
        assert_eq!(loaded.open_nodes, vec![ssh("pve1"), ssh("pve3")]);
        assert_eq!(
            loaded.recent_hosts,
            vec!["pve3".to_string()],
            "the rest is kept"
        );

        // The last one closed: nothing to restore.
        save_open_nodes(&path, &[]);
        assert!(
            settings::Settings::load(&path)
                .unwrap()
                .open_nodes
                .is_empty()
        );
    }

    #[test]
    fn dragged_width_is_clamped() {
        use settings::{SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH};
        assert_eq!(dragged_width(260, 40.4), 300);
        assert_eq!(dragged_width(260, -30.), 230);
        assert_eq!(dragged_width(260, -1000.), SIDEBAR_MIN_WIDTH);
        assert_eq!(dragged_width(260, 1000.), SIDEBAR_MAX_WIDTH);
        assert_eq!(dragged_width(260, f32::NAN), 260);
    }

    #[test]
    fn corrupt_file_is_not_overwritten_by_open_nodes_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        save_open_nodes(&path, &[settings::OpenNode::Ssh("pve1".into())]);
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
    }
}

/// The workspace's wiring, over a temporary settings file and memory
/// secrets: never the user's settings or Keychain. Servers have no secret,
/// so they never connect; tree nodes get addresses that don't parse, so
/// opening one fails at once without touching the network.
#[cfg(test)]
mod workspace_tests {
    use std::collections::BTreeMap;

    use gpui::{TestAppContext, VisualTestContext, WindowHandle};
    use proxmox_api::{ClusterNode, MemorySecrets, SecretStore, Upid};

    use super::*;
    use crate::session::Connector;
    use crate::settings::{OpenNode, Settings};
    use proxmox_api::Timeframe;

    /// No address can be resolved from it: an open fails before any I/O.
    const NO_SUCH_ADDRESS: &str = "pve2:not-a-port";

    fn lab() -> ServerConfig {
        ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: BTreeMap::new(),
            guests: Default::default(),
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        path: PathBuf,
        window: WindowHandle<Workspace>,
        ws: Entity<Workspace>,
    }

    /// A workspace over `settings`, saved to a temporary file first. SSH
    /// goes to a temporary known_hosts, and every connect fails at once.
    fn open(settings: Settings, cx: &mut TestAppContext) -> Env {
        let dir = tempfile::tempdir().unwrap();
        let connector: Connector = Arc::new(|_, _| {
            Box::pin(async { Err(xorp_ssh::SshError::Protocol("no network in tests".into())) })
        });
        let ssh = SshEnv::new(dir.path().join("known_hosts"), None, connector);
        open_with(settings, dir, ssh, cx)
    }

    /// [`open`] with `ssh` as the SSH environment; files go in `dir`.
    fn open_with(
        settings: Settings,
        dir: tempfile::TempDir,
        ssh: SshEnv,
        cx: &mut TestAppContext,
    ) -> Env {
        cx.update(crate::keymap::bind_keys);
        let path = dir.path().join("settings.json");
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let env_path = Some(path.clone());
        let window =
            cx.add_window(|window, cx| Workspace::with_env(env_path, store, ssh, window, cx));
        let ws = window.root(cx).unwrap();
        cx.run_until_parked();
        Env {
            _dir: dir,
            path,
            window,
            ws,
        }
    }

    fn with_lab(open_nodes: &[OpenNode]) -> Settings {
        let mut settings = Settings::default();
        settings.upsert_server(lab());
        settings.set_open_nodes(open_nodes);
        settings
    }

    fn tree(node: &str) -> OpenNode {
        OpenNode::Tree {
            server: "s1".into(),
            node: node.into(),
        }
    }

    fn cluster_node(name: &str, ip: &str) -> ClusterNode {
        ClusterNode {
            name: name.into(),
            ip: Some(ip.into()),
            local: false,
            online: true,
        }
    }

    fn servers(env: &Env, cx: &mut TestAppContext) -> Entity<Servers> {
        env.ws.read_with(cx, |ws, _| ws.servers.clone())
    }

    /// Each node's origin, state and host, in order.
    fn nodes(env: &Env, cx: &mut TestAppContext) -> Vec<(NodeOrigin, NodeState, String)> {
        env.ws.read_with(cx, |ws, cx| {
            ws.nodes
                .iter()
                .map(|e| {
                    let n = e.node.read(cx);
                    (n.origin.clone(), n.state.clone(), n.host.clone())
                })
                .collect()
        })
    }

    fn tree_origin(node: &str) -> NodeOrigin {
        NodeOrigin::Tree {
            server: "s1".into(),
            node: node.into(),
        }
    }

    #[test]
    fn a_restored_tree_node_waits_then_opens() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[tree("pve2")]), &mut cx);
        let restored = nodes(&env, &mut cx);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].0, tree_origin("pve2"));
        assert!(
            matches!(&restored[0].1, NodeState::Waiting { reason } if reason.contains("Lab")),
            "{restored:?}"
        );

        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve2", NO_SUCH_ADDRESS)], cx)
        });
        cx.run_until_parked();
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened[0].0, tree_origin("pve2"));
        assert_eq!(opened[0].2, NO_SUCH_ADDRESS, "opened at its address");
        assert!(!matches!(opened[0].1, NodeState::Waiting { .. }));
        // Still saved as the tree node.
        let saved = Settings::load(&env.path).unwrap();
        assert_eq!(saved.open_nodes, vec![tree("pve2")]);
    }

    /// A node restored on launch meets a changed host key: it stays
    /// disconnected, says to reconnect, and nothing prompts or writes.
    #[test]
    fn restored_node_never_prompts_on_changed_key() {
        const OLD: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6";
        const NEW: &str =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        let mut cx = TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let known_hosts = dir.path().join("known_hosts");
        let contents = format!("pve1 {OLD}\n");
        std::fs::write(&known_hosts, &contents).unwrap();
        let connector: Connector = Arc::new(|_, _| {
            let new = xorp_ssh::PublicKey::from_openssh(NEW).unwrap();
            let old = xorp_ssh::PublicKey::from_openssh(OLD).unwrap();
            Box::pin(async move {
                Err(xorp_ssh::SshError::HostKeyChanged {
                    known_fingerprint: xorp_ssh::fingerprint(&old),
                    presented_fingerprint: xorp_ssh::fingerprint(&new),
                    line: 1,
                    key: Box::new(new),
                    key_type: "ssh-ed25519".into(),
                })
            })
        });
        let ssh = SshEnv::new(known_hosts.clone(), None, connector);
        let mut settings = Settings::default();
        settings.set_open_nodes(&[OpenNode::Ssh("pve1".into())]);
        let env = open_with(settings, dir, ssh, &mut cx);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let reason = loop {
            cx.run_until_parked();
            if let NodeState::Disconnected { reason } = &nodes(&env, &mut cx)[0].1 {
                break reason.clone();
            }
            assert!(std::time::Instant::now() < deadline, "never disconnected");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(
            reason,
            "The host key for pve1 has changed. Reconnect to review the new key."
        );
        let (needs_trust, overlay) = env.ws.read_with(&cx, |ws, cx| {
            (
                ws.nodes[0].node.read(cx).needs_trust(),
                ws.overlay.is_some(),
            )
        });
        assert!(needs_trust, "Reconnect goes through the connect view");
        assert!(!overlay, "no prompt for a restored node");
        assert_eq!(std::fs::read_to_string(&known_hosts).unwrap(), contents);
    }

    #[test]
    fn reset_drops_start_waits() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        env.ws.update(&mut cx, |ws, _| {
            ws.start_waits.push(StartWait {
                server: "s1".into(),
                node: "pve2".into(),
                container: Container {
                    vmid: 102,
                    status: "stopped".into(),
                    name: "db".into(),
                },
                upid: None,
            })
        });
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("other".into()), cx)
        });
        assert_eq!(env.ws.read_with(&cx, |ws, _| ws.start_waits.len()), 1);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("s1".into()), cx)
        });
        assert!(env.ws.read_with(&cx, |ws, _| ws.start_waits.is_empty()));
    }

    /// Remove keeps a tree tab with a shell as an SSH node at its address
    /// and closes one still waiting.
    #[test]
    fn remove_converts_a_live_tree_tab_and_closes_a_waiting_one() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[tree("pve1"), tree("pve2")]), &mut cx);
        // pve2 opens at its address; pve1, not listed, has none and waits.
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve2", NO_SUCH_ADDRESS)], cx)
        });
        cx.run_until_parked();
        let before = nodes(&env, &mut cx);
        assert!(matches!(before[0].1, NodeState::Waiting { .. }));
        assert!(!matches!(before[1].1, NodeState::Waiting { .. }));

        env.window
            .update(&mut cx, |ws, window, cx| ws.remove_server("s1", window, cx))
            .unwrap();
        cx.run_until_parked();
        let after = nodes(&env, &mut cx);
        assert_eq!(after.len(), 1, "{after:?}");
        assert_eq!(
            after[0].0,
            NodeOrigin::Ssh {
                host: NO_SUCH_ADDRESS.into()
            }
        );
        let saved = Settings::load(&env.path).unwrap();
        assert!(saved.servers.is_empty());
        assert_eq!(
            saved.open_nodes,
            vec![OpenNode::Ssh(NO_SUCH_ADDRESS.into())]
        );
    }

    /// ⌘0 shows and focuses the sidebar, Esc there gives focus back, ⌘B
    /// hides it (saved) and ⌘0 brings it back.
    #[test]
    fn sidebar_focus_keys() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let sidebar_focused = |vcx: &mut VisualTestContext| {
            env.window
                .update(vcx, |ws, window, cx| {
                    ws.sidebar.focus_handle(cx).contains_focused(window, cx)
                })
                .unwrap()
        };
        assert!(!sidebar_focused(&mut vcx));

        vcx.simulate_keystrokes("cmd-0");
        assert!(sidebar_focused(&mut vcx));
        vcx.simulate_keystrokes("escape");
        assert!(!sidebar_focused(&mut vcx));
        let status_focused = env
            .window
            .update(&mut vcx, |ws, window, _| ws.status_focus.is_focused(window))
            .unwrap();
        assert!(status_focused, "the empty content area has focus");

        vcx.simulate_keystrokes("cmd-0 cmd-b");
        assert!(!sidebar_focused(&mut vcx));
        assert!(!env.ws.read_with(&vcx, |ws, _| ws.sidebar_shown()));
        assert!(!Settings::load(&env.path).unwrap().sidebar.visible);

        vcx.simulate_keystrokes("cmd-0");
        assert!(sidebar_focused(&mut vcx));
        assert!(Settings::load(&env.path).unwrap().sidebar.visible);
    }

    fn start_wait(env: &Env, upid: &Upid, cx: &mut TestAppContext) {
        env.ws.update(cx, |ws, _| {
            ws.start_waits.push(StartWait {
                server: "s1".into(),
                node: "pve1".into(),
                container: Container {
                    vmid: 102,
                    status: "stopped".into(),
                    name: "db".into(),
                },
                upid: Some(upid.clone()),
            })
        });
    }

    fn finished(env: &Env, upid: &Upid, outcome: TaskOutcome, cx: &mut TestAppContext) {
        servers(env, cx).update(cx, |s, cx| {
            s.emit_for_test(
                ServersEvent::TaskFinished {
                    server: "s1".into(),
                    upid: upid.clone(),
                    outcome,
                },
                cx,
            )
        });
        cx.run_until_parked();
    }

    /// "Start and enter": the Start task ending OK opens the node's
    /// session with the container queued; one that failed opens nothing.
    #[test]
    fn start_and_enter_enters_on_its_task_finishing_ok() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let upid = Upid("UPID:pve1:00001234:00000000:00000000:vzstart:102:root@pam!xorp:".into());

        start_wait(&env, &upid, &mut cx);
        finished(&env, &upid, TaskOutcome::Failed("boom".into()), &mut cx);
        assert!(nodes(&env, &mut cx).is_empty());
        assert!(env.ws.read_with(&cx, |ws, _| ws.start_waits.is_empty()));

        start_wait(&env, &upid, &mut cx);
        finished(&env, &upid, TaskOutcome::Ok, &mut cx);
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, tree_origin("pve1"));
        // The server's nodes aren't known yet: it waits, the container
        // queued until it attaches.
        assert!(matches!(opened[0].1, NodeState::Waiting { .. }));
        let queued = env.ws.read_with(&cx, |ws, _| ws.nodes[0].queued.clone());
        assert_eq!(queued.iter().map(|c| c.vmid).collect::<Vec<_>>(), vec![102]);
        assert!(env.ws.read_with(&cx, |ws, _| ws.start_waits.is_empty()));
    }

    /// The action menu's Run, sent twice (a double press), runs once: the
    /// first closes the menu, and the second finds none.
    #[test]
    fn a_second_run_from_the_menu_is_dropped() {
        use crate::action_menu::ActionMenuEvent;

        // Answers nothing: the Start call stays in flight.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = listener.local_addr().unwrap().port();
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let servers = servers(&env, &mut cx);
        servers.update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![proxmox_api::Resource::Guest {
                    kind: proxmox_api::GuestKind::Lxc,
                    vmid: 102,
                    node: "pve1".into(),
                    name: Some("db".into()),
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
                }],
                cx,
            );
        });
        let key = RowKey::Guest {
            server: "s1".into(),
            vmid: 102,
        };
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.open_menu(key, point(px(10.), px(10.)), window, cx)
            })
            .unwrap();
        let menu = env
            .ws
            .read_with(&cx, |ws, _| ws.menu.as_ref().map(|m| m.view.clone()))
            .expect("the menu is open");
        for _ in 0..2 {
            menu.update(&mut cx, |_, cx| {
                cx.emit(ActionMenuEvent::Run(MenuItem::StartAndEnter))
            });
        }
        env.ws.read_with(&cx, |ws, cx| {
            assert!(ws.menu.is_none());
            assert_eq!(ws.start_waits.len(), 1, "one Start");
            // A second Start would have been refused with a notice.
            assert_eq!(ws.notice, None);
            assert!(servers.read(cx).state("s1").unwrap().pending.contains(&102));
        });
        drop(listener);
    }

    /// Dragging the sidebar's edge resizes it as the pointer moves, within
    /// the limits, and saves the width only on release.
    #[test]
    fn dragging_the_sidebar_edge_resizes_and_saves_on_release() {
        use gpui::Modifiers;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let width = |vcx: &mut VisualTestContext| {
            env.ws.read_with(vcx, |ws, cx| {
                (ws.sidebar_settings.width, ws.sidebar.read(cx).width())
            })
        };
        let saved = || Settings::load(&env.path).unwrap().sidebar.width;
        assert_eq!(width(&mut vcx), (260, px(260.)));
        let at = |x: f32| point(px(x), px(100.));
        let left = Some(MouseButton::Left);

        vcx.simulate_mouse_down(at(260.), MouseButton::Left, Modifiers::none());
        assert!(env.ws.read_with(&vcx, |ws, _| ws.sidebar_drag.is_some()));
        vcx.simulate_mouse_move(at(330.), left, Modifiers::none());
        assert_eq!(width(&mut vcx), (330, px(330.)));
        assert_eq!(saved(), settings::SIDEBAR_WIDTH, "not saved mid-drag");
        vcx.simulate_mouse_move(at(5.), left, Modifiers::none());
        assert_eq!(width(&mut vcx).0, settings::SIDEBAR_MIN_WIDTH);
        vcx.simulate_mouse_move(at(2000.), left, Modifiers::none());
        assert_eq!(width(&mut vcx).0, settings::SIDEBAR_MAX_WIDTH);
        vcx.simulate_mouse_up(at(300.), MouseButton::Left, Modifiers::none());
        assert_eq!(width(&mut vcx), (300, px(300.)));
        assert!(env.ws.read_with(&vcx, |ws, _| ws.sidebar_drag.is_none()));
        assert_eq!(saved(), 300);

        // A move after release changes nothing.
        vcx.simulate_mouse_move(at(400.), None, Modifiers::none());
        assert_eq!(width(&mut vcx).0, 300);
    }

    fn fingerprint(byte: u8) -> Fingerprint {
        vec![format!("{byte:02X}"); 32].join(":").parse().unwrap()
    }

    /// A refused certificate says so in a window notice, pointing where to
    /// go; the same problem again (a retry) isn't told twice until the
    /// server polls fine.
    #[test]
    fn a_certificate_problem_is_told_once() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = closed;
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        let servers = servers(&env, &mut cx);
        let notice = |cx: &mut TestAppContext| env.ws.read_with(cx, |ws, _| ws.notice.clone());
        let clear = |cx: &mut TestAppContext| env.ws.update(cx, |ws, _| ws.notice = None);
        let mismatch = CertProblem::Mismatch {
            expected: fingerprint(0x11),
            presented: fingerprint(0x22),
        };
        let emit = |problem: &CertProblem, cx: &mut TestAppContext| {
            servers.update(cx, |s, cx| {
                s.emit_for_test(ServersEvent::CertProblem("s1".into(), problem.clone()), cx)
            })
        };

        emit(&mismatch, &mut cx);
        assert_eq!(
            notice(&mut cx).as_deref(),
            Some("Lab: certificate changed. Use Trust new certificate… in the server's menu.")
        );
        clear(&mut cx);
        emit(&mismatch, &mut cx);
        assert_eq!(notice(&mut cx), None, "the same problem isn't told again");

        let untrusted = CertProblem::Untrusted {
            presented: fingerprint(0x33),
        };
        emit(&untrusted, &mut cx);
        assert_eq!(
            notice(&mut cx).as_deref(),
            Some("Lab: certificate not trusted. Use Edit… in the server's menu to check it.")
        );
        clear(&mut cx);

        // Polling fine again: the next refusal is told.
        servers.update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        emit(&untrusted, &mut cx);
        assert!(notice(&mut cx).is_some());
    }

    /// A relabelled server's waiting tree nodes say its new name.
    #[test]
    fn waiting_text_follows_a_relabel() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[tree("pve2")]), &mut cx);
        let reason = |cx: &mut TestAppContext| match &nodes(&env, cx)[0].1 {
            NodeState::Waiting { reason } => reason.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(reason(&mut cx), waiting_text("Lab"));
        let mut relabelled = lab();
        relabelled.label = "Lab 2".into();
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.update(relabelled, None, cx));
        cx.run_until_parked();
        assert_eq!(reason(&mut cx), waiting_text("Lab 2"));
    }

    // ---- detail tabs ----

    fn guest_row(
        kind: proxmox_api::GuestKind,
        vmid: u32,
        name: &str,
        status: &str,
    ) -> proxmox_api::Resource {
        proxmox_api::Resource::Guest {
            kind,
            vmid,
            node: "pve1".into(),
            name: Some(name.into()),
            status: status.into(),
            template: vmid >= 9000,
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

    /// Server `id`'s resources: a running container 101 "web", a stopped
    /// VM 102 "win" and a VM template 9000 "tmpl". Told as a change.
    fn set_guests(env: &Env, id: &str, cx: &mut TestAppContext) {
        use proxmox_api::GuestKind::{Lxc, Qemu};
        let resources = vec![
            guest_row(Lxc, 101, "web", "running"),
            guest_row(Qemu, 102, "win", "stopped"),
            guest_row(Qemu, 9000, "tmpl", "stopped"),
        ];
        servers(env, cx).update(cx, |s, cx| {
            s.set_resources_for_test(id, resources, cx);
            s.emit_for_test(ServersEvent::Changed(id.into()), cx);
        });
        cx.run_until_parked();
    }

    fn detail_key(server: &str, vmid: u32) -> TabKey {
        TabKey::Detail {
            server: server.into(),
            vmid,
        }
    }

    fn order(env: &Env, cx: &mut TestAppContext) -> (Vec<TabKey>, Option<usize>) {
        env.ws.read_with(cx, |ws, _| (ws.order.clone(), ws.active))
    }

    fn open_detail(env: &Env, vmid: u32, cx: &mut TestAppContext) {
        env.window
            .update(cx, |ws, window, cx| ws.open_detail("s1", vmid, window, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Detail tab `vmid` of server s1's data.
    fn data(env: &Env, vmid: u32, cx: &mut TestAppContext) -> Entity<DetailData> {
        env.ws.read_with(cx, |ws, _| {
            ws.details
                .iter()
                .find(|d| d.is("s1", vmid))
                .map(|d| d.data.clone())
                .expect("the tab is open")
        })
    }

    fn view(env: &Env, vmid: u32, cx: &mut TestAppContext) -> Entity<GuestDetail> {
        env.ws.read_with(cx, |ws, _| {
            ws.details
                .iter()
                .find(|d| d.is("s1", vmid))
                .map(|d| d.view.clone())
                .expect("the tab is open")
        })
    }

    fn saved_details(env: &Env) -> Vec<OpenNode> {
        Settings::load(&env.path).unwrap().open_nodes
    }

    /// Enter on a guest row opens its detail tab, labelled with its name
    /// and focused; Enter again on an open one focuses it, adding nothing.
    #[test]
    fn enter_opens_then_focuses_detail() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        let enter = |vmid: u32, cx: &mut TestAppContext| {
            let sidebar = env.ws.read_with(cx, |ws, _| ws.sidebar.clone());
            sidebar.update(cx, |_, cx| {
                cx.emit(SidebarEvent::Primary(RowKey::Guest {
                    server: "s1".into(),
                    vmid,
                }))
            });
            cx.run_until_parked();
        };
        let focused = |vmid: u32, cx: &mut TestAppContext| {
            let view = view(&env, vmid, cx);
            env.window
                .update(cx, |_, window, cx| view.focus_handle(cx).is_focused(window))
                .unwrap()
        };

        enter(101, &mut cx);
        assert_eq!(order(&env, &mut cx), (vec![detail_key("s1", 101)], Some(0)));
        assert!(focused(101, &mut cx));
        let label = env
            .ws
            .read_with(&cx, |ws, cx| ws.label(&detail_key("s1", 101), cx));
        assert_eq!(label, "web");

        enter(102, &mut cx);
        enter(101, &mut cx);
        assert_eq!(
            order(&env, &mut cx),
            (vec![detail_key("s1", 101), detail_key("s1", 102)], Some(0)),
            "the second Enter focuses, adding no tab"
        );
        assert!(focused(101, &mut cx));
        // A template opens one too.
        enter(9000, &mut cx);
        assert_eq!(order(&env, &mut cx).0.len(), 3);
        assert_eq!(
            saved_details(&env),
            vec![
                OpenNode::Detail {
                    server: "s1".into(),
                    detail: 101
                },
                OpenNode::Detail {
                    server: "s1".into(),
                    detail: 102
                },
                OpenNode::Detail {
                    server: "s1".into(),
                    detail: 9000
                },
            ],
            "saved in tab order"
        );
    }

    /// A saved detail entry reopens on launch, waiting for its server:
    /// labelled by VMID until the guest's name is known, then by name.
    #[test]
    fn detail_tab_restores() {
        let entry: OpenNode = serde_json::from_str(r#"{"server":"a","detail":101}"#).unwrap();
        let mut config = lab();
        config.id = "a".into();
        let mut settings = Settings::default();
        settings.upsert_server(config);
        settings.set_open_nodes(&[entry]);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        assert_eq!(order(&env, &mut cx), (vec![detail_key("a", 101)], Some(0)));
        let label = |cx: &mut TestAppContext| {
            env.ws
                .read_with(cx, |ws, cx| ws.label(&detail_key("a", 101), cx))
        };
        assert_eq!(label(&mut cx), "101");
        let node = |cx: &mut TestAppContext| {
            env.ws
                .read_with(cx, |ws, cx| ws.details[0].data.read(cx).node.clone())
        };
        assert_eq!(node(&mut cx), "", "not known yet");

        set_guests(&env, "a", &mut cx);
        assert_eq!(label(&mut cx), "web");
        assert_eq!(node(&mut cx), "pve1");
        assert!(
            env.ws
                .read_with(&cx, |ws, cx| !ws.details[0].data.read(cx).gone)
        );
    }

    /// A detail entry of a server no longer configured is dropped (and the
    /// file rewritten without it); a guest session entry survives the
    /// save for Task 8.
    #[test]
    fn detail_for_removed_server_dropped() {
        let guest = OpenNode::Guest {
            server: "s1".into(),
            guest: 103,
        };
        let kept = OpenNode::Detail {
            server: "s1".into(),
            detail: 102,
        };
        let settings = with_lab(&[
            OpenNode::Detail {
                server: "gone".into(),
                detail: 101,
            },
            kept.clone(),
            OpenNode::Guest {
                server: "gone".into(),
                guest: 104,
            },
            guest.clone(),
        ]);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        // The guest session comes back too, as its own (status) tab.
        assert_eq!(
            order(&env, &mut cx),
            (
                vec![detail_key("s1", 102), TabKey::Status { node: 0 }],
                Some(0)
            )
        );
        assert_eq!(saved_details(&env), vec![kept.clone(), guest.clone()]);
        // A later save keeps the guest entry, in tab order.
        set_guests(&env, "s1", &mut cx);
        open_detail(&env, 101, &mut cx);
        assert_eq!(
            saved_details(&env),
            vec![
                kept,
                guest,
                OpenNode::Detail {
                    server: "s1".into(),
                    detail: 101
                },
            ]
        );
    }

    /// ⌘W closes the active detail tab (saved), focusing a neighbour; the
    /// last one closed leaves the empty content area.
    #[test]
    fn cmd_w_closes_detail() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        open_detail(&env, 101, &mut cx);
        open_detail(&env, 102, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        vcx.simulate_keystrokes("cmd-w");
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| (ws.order.clone(), ws.active)),
            (vec![detail_key("s1", 101)], Some(0))
        );
        assert_eq!(
            saved_details(&env),
            vec![OpenNode::Detail {
                server: "s1".into(),
                detail: 101
            }]
        );
        let focused = env
            .window
            .update(&mut vcx, |ws, window, cx| {
                ws.details[0].view.focus_handle(cx).is_focused(window)
            })
            .unwrap();
        assert!(focused, "the remaining tab has focus");
        vcx.simulate_keystrokes("cmd-w");
        env.window
            .update(&mut vcx, |ws, window, _| {
                assert!(!ws.has_tabs());
                assert!(ws.status_focus.is_focused(window), "the empty area");
            })
            .unwrap();
        assert_eq!(saved_details(&env), vec![]);
    }

    /// ⌘1…⌘9 and ⌘⇧[ ] reach detail tabs like any other; a detail tab
    /// ignores ⌘D, ⌘⇧D, ⌘⌥arrows, ⌘T and ⌘R.
    #[test]
    fn cmd_digit_selects_detail() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        open_detail(&env, 101, &mut cx);
        open_detail(&env, 102, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let active = |vcx: &mut VisualTestContext| env.ws.read_with(vcx, |ws, _| ws.active);
        assert_eq!(active(&mut vcx), Some(1));
        vcx.simulate_keystrokes("cmd-1");
        assert_eq!(active(&mut vcx), Some(0));
        vcx.simulate_keystrokes("cmd-2");
        assert_eq!(active(&mut vcx), Some(1));
        vcx.simulate_keystrokes("cmd-9");
        assert_eq!(active(&mut vcx), Some(1), "no such tab");
        vcx.simulate_keystrokes("cmd-}");
        assert_eq!(active(&mut vcx), Some(0));
        vcx.simulate_keystrokes("cmd-d cmd-shift-d cmd-alt-left cmd-t cmd-r");
        assert_eq!(
            env.ws.read_with(&vcx, |ws, _| (ws.order.len(), ws.active)),
            (2, Some(0))
        );
    }

    /// ⌥1 ⌥2 ⌥3 switch sections; Config and Snapshots are wanted when
    /// first shown; ⌘⇧R wants everything.
    #[test]
    fn alt_digits_switch_sections() {
        use crate::guest_detail::{DetailKind, Section};

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        open_detail(&env, 101, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let section =
            |vcx: &mut VisualTestContext| view(&env, 101, vcx).read_with(vcx, |v, _| v.section());
        let wanted = |kind, vcx: &mut VisualTestContext| {
            data(&env, 101, vcx).read_with(vcx, |d, _| d.wanted(kind))
        };
        assert_eq!(section(&mut vcx), Section::Summary);
        // Summary lists the config's static addresses: it wants the config.
        assert!(wanted(DetailKind::Config, &mut vcx));
        assert!(!wanted(DetailKind::Snapshots, &mut vcx));

        vcx.simulate_keystrokes("alt-2");
        assert_eq!(section(&mut vcx), Section::Config);
        assert!(wanted(DetailKind::Config, &mut vcx));
        assert!(!wanted(DetailKind::Snapshots, &mut vcx));
        vcx.simulate_keystrokes("alt-3");
        assert_eq!(section(&mut vcx), Section::Snapshots);
        assert!(wanted(DetailKind::Snapshots, &mut vcx));
        vcx.simulate_keystrokes("alt-1");
        assert_eq!(section(&mut vcx), Section::Summary);

        // ⌘⇧R on a fresh tab, still on Summary: everything is wanted.
        open_detail(&env, 102, &mut vcx);
        let fresh = data(&env, 102, &mut vcx);
        assert!(!fresh.read_with(&vcx, |d, _| d.wanted(DetailKind::Snapshots)));
        vcx.simulate_keystrokes("cmd-shift-r");
        fresh.read_with(&vcx, |d, _| {
            for kind in DetailKind::ALL {
                assert!(d.wanted(kind), "{kind:?}");
            }
        });
    }

    /// Only the active detail tab is visible (polls), and none while the
    /// window is hidden.
    #[test]
    fn visible_follows_active_tab() {
        use gpui::WindowVisibility;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_guests(&env, "s1", &mut cx);
        open_detail(&env, 101, &mut cx);
        open_detail(&env, 102, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let visible = |vcx: &mut VisualTestContext| {
            [101, 102].map(|vmid| data(&env, vmid, vcx).read_with(vcx, |d, _| d.visible))
        };
        assert_eq!(visible(&mut vcx), [false, true]);
        vcx.simulate_keystrokes("cmd-1");
        assert_eq!(visible(&mut vcx), [true, false]);

        vcx.simulate_visibility_change(WindowVisibility::Hidden);
        assert_eq!(visible(&mut vcx), [false, false]);
        vcx.simulate_visibility_change(WindowVisibility::Visible);
        assert_eq!(visible(&mut vcx), [true, false]);

        // Closing the active one shows its neighbour.
        let closed = data(&env, 101, &mut vcx);
        vcx.simulate_keystrokes("cmd-w");
        assert!(!closed.read_with(&vcx, |d, _| d.visible));
        assert!(data(&env, 102, &mut vcx).read_with(&vcx, |d, _| d.visible));
    }

    // ---- node detail tabs ----

    fn node_key(server: &str, name: &str) -> TabKey {
        TabKey::NodeDetail {
            server: server.into(),
            name: name.into(),
        }
    }

    /// Server s1's resources: node pve1 with the guests of
    /// [`set_guests`]. Told as a change.
    fn set_lab(env: &Env, cx: &mut TestAppContext) {
        use proxmox_api::GuestKind::{Lxc, Qemu};
        let resources = vec![
            proxmox_api::Resource::Node {
                node: "pve1".into(),
                status: "online".into(),
                cpu: None,
                maxcpu: None,
                mem: None,
                maxmem: None,
            },
            guest_row(Lxc, 101, "web", "running"),
            guest_row(Qemu, 102, "win", "stopped"),
        ];
        servers(env, cx).update(cx, |s, cx| {
            s.set_resources_for_test("s1", resources, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
    }

    fn open_node_detail(env: &Env, node: &str, cx: &mut TestAppContext) {
        env.window
            .update(cx, |ws, window, cx| {
                ws.open_node_detail("s1", node, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn node_view(env: &Env, node: &str, cx: &mut TestAppContext) -> Entity<NodeDetail> {
        env.ws.read_with(cx, |ws, _| {
            ws.node_details
                .iter()
                .find(|d| d.is("s1", node))
                .map(|d| d.view.clone())
                .expect("the node tab is open")
        })
    }

    fn node_data(env: &Env, node: &str, cx: &mut TestAppContext) -> Entity<NodeData> {
        env.ws.read_with(cx, |ws, _| {
            ws.node_details
                .iter()
                .find(|d| d.is("s1", node))
                .map(|d| d.data.clone())
                .expect("the node tab is open")
        })
    }

    /// Focuses the sidebar and walks it to the row `key`.
    fn select_row(env: &Env, key: &RowKey, vcx: &mut VisualTestContext) {
        vcx.simulate_keystrokes("cmd-0");
        let sidebar = env.ws.read_with(vcx, |ws, _| ws.sidebar.clone());
        for step in ["up", "down"] {
            for _ in 0..20 {
                if sidebar.read_with(vcx, |s, _| s.selected() == Some(key)) {
                    return;
                }
                vcx.simulate_keystrokes(step);
            }
        }
        panic!("no row {key:?}");
    }

    fn node_row() -> RowKey {
        RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        }
    }

    /// ⌘I on a node row opens its node tab, focused and saved; ⌘I again
    /// focuses it, adding nothing.
    #[test]
    fn cmd_i_opens_node_tab_then_focuses() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| (ws.order.clone(), ws.active)),
            (vec![node_key("s1", "pve1")], Some(0))
        );
        let focused = |vcx: &mut VisualTestContext| {
            let view = node_view(&env, "pve1", vcx);
            env.window
                .update(vcx, |_, window, cx| {
                    view.focus_handle(cx).is_focused(window)
                })
                .unwrap()
        };
        assert!(focused(&mut vcx));
        let label = env
            .ws
            .read_with(&vcx, |ws, cx| ws.label(&node_key("s1", "pve1"), cx));
        assert_eq!(label, "pve1");
        assert_eq!(
            saved_details(&env),
            vec![OpenNode::NodeDetail {
                server: "s1".into(),
                node_detail: "pve1".into()
            }]
        );

        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.order.len()), 1);
        assert!(focused(&mut vcx));
        assert!(nodes(&env, &mut vcx).is_empty(), "no shell opened");
    }

    /// ⌘I on a guest row opens the guest's (M4) detail tab.
    #[test]
    fn cmd_i_on_guest_opens_guest_tab() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let guest = RowKey::Guest {
            server: "s1".into(),
            vmid: 102,
        };
        select_row(&env, &guest, &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        assert_eq!(
            env.ws
                .read_with(&vcx, |ws, _| (ws.order.clone(), ws.active)),
            (vec![detail_key("s1", 102)], Some(0))
        );
        // On a server row it does nothing.
        select_row(&env, &RowKey::Server("s1".into()), &mut vcx);
        vcx.simulate_keystrokes("cmd-i");
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.order.len()), 1);
    }

    /// Enter on a node row still opens its shell, not its node tab.
    #[test]
    fn enter_on_node_still_opens_shell() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve1", NO_SUCH_ADDRESS)], cx)
        });
        set_lab(&env, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        select_row(&env, &node_row(), &mut vcx);
        vcx.simulate_keystrokes("enter");
        let origins: Vec<NodeOrigin> = nodes(&env, &mut vcx).into_iter().map(|n| n.0).collect();
        assert_eq!(origins, vec![tree_origin("pve1")]);
        assert!(env.ws.read_with(&vcx, |ws, _| ws.node_details.is_empty()));
    }

    /// ⌘↩ on a node: Open details opens its node tab.
    #[test]
    fn menu_open_details_on_node() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.run_menu_item(&node_row(), MenuItem::OpenDetails, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(
            order(&env, &mut cx),
            (vec![node_key("s1", "pve1")], Some(0))
        );
    }

    /// A saved node tab entry reopens on launch, labelled by the node.
    #[test]
    fn node_tab_restores() {
        let entry: OpenNode =
            serde_json::from_str(r#"{"server":"a","node_detail":"pve1"}"#).unwrap();
        let mut config = lab();
        config.id = "a".into();
        let mut settings = Settings::default();
        settings.upsert_server(config);
        settings.set_open_nodes(std::slice::from_ref(&entry));
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        assert_eq!(order(&env, &mut cx), (vec![node_key("a", "pve1")], Some(0)));
        let label = env
            .ws
            .read_with(&cx, |ws, cx| ws.label(&node_key("a", "pve1"), cx));
        assert_eq!(label, "pve1");
        assert_eq!(saved_details(&env), vec![entry]);
        let visible = env
            .ws
            .read_with(&cx, |ws, cx| ws.node_details[0].data.read(cx).visible);
        assert!(visible, "the active tab polls");
    }

    /// A node tab entry of a server no longer configured is dropped, and
    /// the file rewritten without it.
    #[test]
    fn node_tab_for_removed_server_dropped() {
        let kept = OpenNode::NodeDetail {
            server: "s1".into(),
            node_detail: "pve1".into(),
        };
        let settings = with_lab(&[
            OpenNode::NodeDetail {
                server: "gone".into(),
                node_detail: "pve1".into(),
            },
            kept.clone(),
        ]);
        let mut cx = TestAppContext::single();
        let env = open(settings, &mut cx);
        assert_eq!(
            order(&env, &mut cx),
            (vec![node_key("s1", "pve1")], Some(0))
        );
        assert_eq!(saved_details(&env), vec![kept]);
    }

    /// Removing a server closes its node tabs.
    #[test]
    fn remove_server_closes_node_tabs() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        open_node_detail(&env, "pve1", &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| ws.remove_server("s1", window, cx))
            .unwrap();
        cx.run_until_parked();
        assert_eq!(order(&env, &mut cx), (vec![], None));
        assert_eq!(saved_details(&env), vec![]);
    }

    /// A guest clicked in a who list opens (or focuses) its tab.
    #[test]
    fn who_row_opens_guest_tab() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        open_node_detail(&env, "pve1", &mut cx);
        node_view(&env, "pve1", &mut cx).update(&mut cx, |_, cx| {
            cx.emit(NodeDetailEvent::OpenGuest { vmid: 101 })
        });
        cx.run_until_parked();
        assert_eq!(
            order(&env, &mut cx),
            (vec![node_key("s1", "pve1"), detail_key("s1", 101)], Some(1))
        );
    }

    /// `1`…`5` pick the range while the node tab has focus; ⌘⇧R and ⌘W
    /// work there too.
    #[test]
    fn range_keys_switch_range() {
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        open_node_detail(&env, "pve1", &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let data = node_data(&env, "pve1", &mut vcx);
        let range = |vcx: &mut VisualTestContext| data.read_with(vcx, |d, _| d.range);
        assert_eq!(range(&mut vcx), Timeframe::Day);
        vcx.simulate_keystrokes("3");
        assert_eq!(range(&mut vcx), Timeframe::Week);
        vcx.simulate_keystrokes("5");
        assert_eq!(range(&mut vcx), Timeframe::Year);
        vcx.simulate_keystrokes("4");
        assert_eq!(range(&mut vcx), Timeframe::Month);
        vcx.simulate_keystrokes("1");
        assert_eq!(range(&mut vcx), Timeframe::Hour);
        vcx.simulate_keystrokes("2");
        assert_eq!(range(&mut vcx), Timeframe::Day);
        vcx.simulate_keystrokes("cmd-shift-r");
        // Not in the sidebar: typing there filters.
        vcx.simulate_keystrokes("cmd-0 3");
        assert_eq!(range(&mut vcx), Timeframe::Day);
        vcx.simulate_keystrokes("escape escape");
        vcx.simulate_keystrokes("cmd-w");
        assert_eq!(env.ws.read_with(&vcx, |ws, _| ws.order.len()), 0);
        assert!(!data.read_with(&vcx, |d, _| d.visible), "closed: hidden");
    }

    /// Only the active node tab is visible (polls), and none while the
    /// window is hidden.
    #[test]
    fn node_tab_visibility_follows_active() {
        use gpui::WindowVisibility;

        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        set_lab(&env, &mut cx);
        open_node_detail(&env, "pve1", &mut cx);
        open_detail(&env, 101, &mut cx);
        let mut vcx = VisualTestContext::from_window(env.window.into(), &cx);
        let node = node_data(&env, "pve1", &mut vcx);
        let visible = |vcx: &mut VisualTestContext| {
            (
                node.read_with(vcx, |d, _| d.visible),
                data(&env, 101, vcx).read_with(vcx, |d, _| d.visible),
            )
        };
        assert_eq!(visible(&mut vcx), (false, true));
        vcx.simulate_keystrokes("cmd-1");
        assert_eq!(visible(&mut vcx), (true, false));
        vcx.simulate_visibility_change(WindowVisibility::Hidden);
        assert_eq!(visible(&mut vcx), (false, false));
        vcx.simulate_visibility_change(WindowVisibility::Visible);
        assert_eq!(visible(&mut vcx), (true, false));
    }

    // ---- guest sessions ----

    /// Each connect's `user@host:port`, in order.
    type Calls = Arc<std::sync::Mutex<Vec<String>>>;

    fn refused() -> xorp_ssh::SshError {
        xorp_ssh::SshError::Io(std::io::Error::from(std::io::ErrorKind::ConnectionRefused))
    }

    fn auth_failed() -> xorp_ssh::SshError {
        xorp_ssh::SshError::AuthFailed {
            user: "root".into(),
            port: 22,
            tried: Vec::new(),
            server_methods: vec!["publickey".into()],
        }
    }

    /// A workspace over `settings` whose connector records each call and
    /// fails it with `answer(hostname)`; `None` never answers.
    fn open_recording(
        settings: Settings,
        answer: fn(&str) -> Option<xorp_ssh::SshError>,
        cx: &mut TestAppContext,
    ) -> (Env, Calls) {
        let dir = tempfile::tempdir().unwrap();
        let calls: Calls = Arc::default();
        let seen = calls.clone();
        let connector: Connector = Arc::new(move |spec, _| {
            seen.lock()
                .unwrap()
                .push(format!("{}@{}:{}", spec.user, spec.hostname, spec.port));
            let error = answer(&spec.hostname);
            Box::pin(async move {
                match error {
                    Some(e) => Err(e),
                    None => std::future::pending().await,
                }
            })
        });
        let ssh = SshEnv::new(dir.path().join("known_hosts"), None, connector);
        (open_with(settings, dir, ssh, cx), calls)
    }

    /// Runs GPUI (and the connects on tokio) until `done`.
    fn wait_until(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn calls_now(calls: &Calls) -> Vec<String> {
        calls.lock().unwrap().clone()
    }

    fn guest(vmid: u32) -> NodeOrigin {
        NodeOrigin::Guest {
            server: "s1".into(),
            vmid,
        }
    }

    /// Review Focus #5's Docker host: VM 101 "docker", running, its agent
    /// answering with loopback, a LAN address, docker0 and Tailscale; and
    /// a stopped VM 102 "off".
    fn docker_resources(env: &Env, cx: &mut TestAppContext) {
        use proxmox_api::GuestKind::Qemu;
        let resources = vec![
            guest_row(Qemu, 101, "docker", "running"),
            guest_row(Qemu, 102, "off", "stopped"),
        ];
        servers(env, cx).update(cx, |s, cx| {
            s.set_resources_for_test("s1", resources, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
    }

    fn docker_ifaces() -> Vec<proxmox_api::GuestInterface> {
        let ifc = |name: &str, addrs: &[&str]| proxmox_api::GuestInterface {
            name: name.into(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        };
        vec![
            ifc("lo", &["127.0.0.1"]),
            ifc("eth0", &["192.168.1.40", "fe80::1", "2001:db8::40"]),
            ifc("docker0", &["172.17.0.1"]),
            ifc("tailscale0", &["100.101.2.3"]),
        ]
    }

    /// Opens guest 101's detail tab with the Docker host's status and
    /// addresses in it (as a poll would have left them).
    fn docker_tab(env: &Env, cx: &mut TestAppContext) {
        open_detail(env, 101, cx);
        let status = proxmox_api::GuestStatus {
            status: "running".into(),
            uptime: Some(3600),
            cpu: Some(0.1),
            cpus: Some(2),
            mem: Some(1 << 30),
            maxmem: Some(4 << 30),
            agent: true,
        };
        data(env, 101, cx).update(cx, |d, cx| {
            d.set_for_test(Some(status), Some(Ok(docker_ifaces())), cx)
        });
        cx.run_until_parked();
    }

    fn ssh_to(env: &Env, vmid: u32, clicked: Option<&str>, cx: &mut TestAppContext) {
        let clicked = clicked.map(|ip| ip.parse().unwrap());
        env.window
            .update(cx, |ws, window, cx| {
                ws.ssh_to_guest("s1", vmid, clicked, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn node_entity(env: &Env, i: usize, cx: &mut TestAppContext) -> Entity<NodeSession> {
        env.ws.read_with(cx, |ws, _| ws.nodes[i].node.clone())
    }

    fn state_of(env: &Env, i: usize, cx: &mut TestAppContext) -> NodeState {
        node_entity(env, i, cx).read_with(cx, |n, _| n.state.clone())
    }

    #[test]
    fn ssh_opens_guest_session_labelled_by_name() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);

        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, guest(101));
        let (label, active_label) = env.ws.read_with(&cx, |ws, cx| {
            let key = ws.active_key().unwrap();
            (ws.nodes[0].node.read(cx).label(), ws.label(&key, cx))
        });
        assert_eq!(label, "docker");
        assert_eq!(active_label, "docker", "its tab is shown");
        // The Tailscale address first, as root.
        wait_until(&mut cx, "the first connect", |_| {
            !calls_now(&calls).is_empty()
        });
        assert_eq!(calls_now(&calls)[0], "root@100.101.2.3:22");
        // Saved as a guest session, in tab order after the detail tab.
        assert_eq!(
            saved_details(&env),
            vec![
                OpenNode::Detail {
                    server: "s1".into(),
                    detail: 101
                },
                OpenNode::Guest {
                    server: "s1".into(),
                    guest: 101
                },
            ]
        );
        // Its tree row shows the session glyph.
        let sidebar = env.ws.read_with(&cx, |ws, _| ws.sidebar.clone());
        let marked: Vec<RowKey> = sidebar.read_with(&cx, |s, _| {
            s.rows()
                .iter()
                .filter(|r| r.session)
                .map(|r| r.key.clone())
                .collect()
        });
        assert_eq!(
            marked,
            vec![RowKey::Guest {
                server: "s1".into(),
                vmid: 101
            }]
        );
    }

    /// The Summary draws: the Docker host's addresses, SSH and figures;
    /// a stopped guest's why-line and disabled SSH.
    #[test]
    fn summary_draws() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(env.window.into(), |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap()
        };
        draw(&mut cx);
        view(&env, 101, &mut cx).update(&mut cx, |v, cx| v.toggle_show_all(cx));
        draw(&mut cx);
        open_detail(&env, 102, &mut cx);
        draw(&mut cx);
    }

    #[test]
    fn second_ssh_focuses() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        // Back to the detail tab, then SSH again: the session is focused,
        // not opened twice.
        open_detail(&env, 101, &mut cx);
        assert!(matches!(
            env.ws.read_with(&cx, |ws, _| ws.active_key()),
            Some(TabKey::Detail { .. })
        ));
        ssh_to(&env, 101, None, &mut cx);
        assert_eq!(nodes(&env, &mut cx).len(), 1);
        let active = env
            .ws
            .read_with(&cx, |ws, _| ws.active_key().and_then(|k| k.node()));
        assert_eq!(active, Some(0));
    }

    #[test]
    fn guest_and_node_sessions_distinct() {
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_nodes_for_test("s1", vec![cluster_node("pve1", NO_SUCH_ADDRESS)], cx)
        });
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.open_tree_node("s1", "pve1", window, cx);
            })
            .unwrap();
        ssh_to(&env, 101, None, &mut cx);
        let origins: Vec<NodeOrigin> = nodes(&env, &mut cx).into_iter().map(|n| n.0).collect();
        assert_eq!(origins, vec![tree_origin("pve1"), guest(101)]);
        // Each opens its own again.
        env.window
            .update(&mut cx, |ws, window, cx| {
                ws.open_tree_node("s1", "pve1", window, cx);
            })
            .unwrap();
        ssh_to(&env, 101, None, &mut cx);
        assert_eq!(nodes(&env, &mut cx).len(), 2);
    }

    /// Review Focus #5: refused at the Tailscale address, it tries the LAN
    /// address next and says so; refused at login there, it stops and
    /// offers another user. Every address refusing ends on the last error.
    #[test]
    fn failover_tries_next_on_refused_not_on_auth() {
        // Refused, then the LAN address is being tried.
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(
            with_lab(&[]),
            |host| (host == "100.101.2.3").then(refused),
            &mut cx,
        );
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "the second address", |_| {
            calls_now(&calls).len() == 2
        });
        assert_eq!(
            calls_now(&calls),
            ["root@100.101.2.3:22", "root@192.168.1.40:22"]
        );
        let session = node_entity(&env, 0, &mut cx);
        session.read_with(&cx, |n, _| {
            assert_eq!(n.state, NodeState::Connecting);
            assert_eq!(
                n.note(),
                Some("Couldn't reach 100.101.2.3, trying 192.168.1.40…")
            );
        });

        // Refused at login: one call, no fall-through, "Change user…".
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(auth_failed()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "the login refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        cx.run_until_parked();
        assert_eq!(calls_now(&calls), ["root@100.101.2.3:22"]);
        let session = node_entity(&env, 0, &mut cx);
        assert!(session.read_with(&cx, |n, _| n.change_user_offered()));
        assert_eq!(CHANGE_USER, "Change user…");
        // It opens the user form.
        env.window
            .update(&mut cx, |ws, window, cx| ws.change_user(0, window, cx))
            .unwrap();
        let form = env.ws.read_with(&cx, |ws, _| match &ws.overlay {
            Some(Overlay::GuestSsh { user, vmid, .. }) => Some((*user, *vmid)),
            _ => None,
        });
        assert_eq!(form, Some((true, 101)));

        // Everything refused: each once, then the last error.
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "every address refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(
            calls_now(&calls),
            [
                "root@100.101.2.3:22",
                "root@192.168.1.40:22",
                "root@2001:db8::40:22"
            ]
        );
        let NodeState::Disconnected { reason } = state_of(&env, 0, &mut cx) else {
            unreachable!()
        };
        assert!(reason.contains("2001:db8::40"), "{reason}");
        let session = node_entity(&env, 0, &mut cx);
        assert!(!session.read_with(&cx, |n, _| n.change_user_offered()));
        assert_eq!(
            session.read_with(&cx, |n, _| n.note().map(str::to_owned)),
            None
        );
    }

    #[test]
    fn override_has_no_failover() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        let settings = crate::settings::GuestSettings {
            user: Some("ubuntu".into()),
            address: Some("10.9.9.9:2222".into()),
        };
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_guest_settings("s1", 101, settings, cx)
        });
        // Even with an address clicked, the override is the only one.
        ssh_to(&env, 101, Some("192.168.1.40"), &mut cx);
        wait_until(&mut cx, "the override refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(calls_now(&calls), ["ubuntu@10.9.9.9:2222"]);
    }

    #[test]
    fn clicked_address_not_saved() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| None, &mut cx);
        docker_resources(&env, &mut cx);
        docker_tab(&env, &mut cx);
        let before = Settings::load(&env.path).unwrap();
        ssh_to(&env, 101, Some("192.168.1.40"), &mut cx);
        wait_until(&mut cx, "the connect", |_| !calls_now(&calls).is_empty());
        assert_eq!(calls_now(&calls), ["root@192.168.1.40:22"], "clicked first");
        let after = Settings::load(&env.path).unwrap();
        assert_eq!(
            after.servers, before.servers,
            "nothing about the guest saved"
        );
        assert!(after.servers[0].guests.is_empty());
    }

    /// A guest session saved open comes back waiting for an address, under
    /// the guest's name once known, then connects once its addresses are,
    /// without prompting.
    #[test]
    fn restored_guest_session_waits_then_resolves() {
        let mut cx = TestAppContext::single();
        let saved = with_lab(&[OpenNode::Guest {
            server: "s1".into(),
            guest: 101,
        }]);
        let (env, calls) = open_recording(saved, |_| Some(refused()), &mut cx);
        let restored = nodes(&env, &mut cx);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].0, guest(101));
        assert_eq!(
            restored[0].1,
            NodeState::Waiting {
                reason: "Waiting for an address for 101…".into()
            }
        );
        // The launch rewrote nothing.
        assert_eq!(
            saved_details(&env),
            vec![OpenNode::Guest {
                server: "s1".into(),
                guest: 101
            }]
        );
        docker_resources(&env, &mut cx);
        assert_eq!(
            state_of(&env, 0, &mut cx),
            NodeState::Waiting {
                reason: "Waiting for an address for docker…".into()
            }
        );
        assert!(calls_now(&calls).is_empty());
        docker_tab(&env, &mut cx);
        wait_until(&mut cx, "every address refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(calls_now(&calls)[0], "root@100.101.2.3:22");
        assert!(
            env.ws.read_with(&cx, |ws, _| ws.overlay.is_none()),
            "a restored session never prompts"
        );
    }

    #[test]
    fn stopped_guest_ssh_disabled() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        open_detail(&env, 102, &mut cx);
        let running = data(&env, 102, &mut cx).read_with(&cx, |d, _| d.running());
        assert_eq!(
            crate::guest_detail::summary::ssh_disabled_reason(running),
            Some("Start the guest first.")
        );
        ssh_to(&env, 102, None, &mut cx);
        assert!(nodes(&env, &mut cx).is_empty(), "no session");
        assert_eq!(
            env.ws.read_with(&cx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Start the guest first.")
        );
        assert!(calls_now(&calls).is_empty());
    }

    /// I1: the Summary's "Shell (pct enter)" does what the menu item does:
    /// the node's session opens with the container queued. A stopped
    /// container is refused.
    #[test]
    fn detail_pct_enter_opens_the_node_shell() {
        use proxmox_api::GuestKind::Lxc;
        let mut cx = TestAppContext::single();
        let env = open(with_lab(&[]), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_resources_for_test(
                "s1",
                vec![
                    guest_row(Lxc, 101, "web", "running"),
                    guest_row(Lxc, 103, "db", "stopped"),
                ],
                cx,
            );
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();

        open_detail(&env, 103, &mut cx);
        view(&env, 103, &mut cx).update(&mut cx, |_, cx| cx.emit(GuestDetailEvent::PctEnter));
        cx.run_until_parked();
        assert!(nodes(&env, &mut cx).is_empty(), "stopped: nothing opens");
        assert_eq!(
            env.ws.read_with(&cx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Start the guest first.")
        );

        open_detail(&env, 101, &mut cx);
        // The Summary draws with the button.
        cx.update_window(env.window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        view(&env, 101, &mut cx).update(&mut cx, |_, cx| cx.emit(GuestDetailEvent::PctEnter));
        cx.run_until_parked();
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, tree_origin("pve1"));
        let queued = env.ws.read_with(&cx, |ws, _| ws.nodes[0].queued.clone());
        assert_eq!(queued.iter().map(|c| c.vmid).collect::<Vec<_>>(), vec![101]);
    }

    /// M1: a hidden detail tab's last status says stopped, but the guest
    /// has since started (a later resources list says so): SSH isn't
    /// refused, and the tab itself counts it running.
    #[test]
    fn hidden_tab_stale_stopped_does_not_refuse_ssh() {
        use proxmox_api::GuestKind::Qemu;
        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        open_detail(&env, 102, &mut cx);
        let stopped = proxmox_api::GuestStatus {
            status: "stopped".into(),
            uptime: None,
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent: true,
        };
        data(&env, 102, &mut cx).update(&mut cx, |d, cx| {
            d.set_visible(false, cx);
            d.set_for_test(Some(stopped), None, cx)
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        // Started from the tree: the next resources list has it running.
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_resources_for_test(
                "s1",
                vec![
                    guest_row(Qemu, 101, "docker", "running"),
                    guest_row(Qemu, 102, "off", "running"),
                ],
                cx,
            );
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        cx.run_until_parked();
        assert!(data(&env, 102, &mut cx).read_with(&cx, |d, _| d.running()));
        ssh_to(&env, 102, None, &mut cx);
        assert_ne!(
            env.ws.read_with(&cx, |ws, _| ws.notice.clone()).as_deref(),
            Some("Start the guest first.")
        );
        let opened = nodes(&env, &mut cx);
        assert_eq!(opened.len(), 1);
        assert_eq!(opened[0].0, guest(102));

        // A status newer than the list wins again: stopped once more.
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        let stopped = proxmox_api::GuestStatus {
            status: "stopped".into(),
            uptime: None,
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent: true,
        };
        data(&env, 102, &mut cx).update(&mut cx, |d, cx| d.set_for_test(Some(stopped), None, cx));
        assert!(!data(&env, 102, &mut cx).read_with(&cx, |d, _| d.running()));
    }

    /// I2: the one-shot fetch's address query is refused (403): the
    /// waiting session stops waiting and says which permission, instead of
    /// waiting for an address forever.
    #[test]
    fn forbidden_addrs_stop_a_waiting_session() {
        use proxmox_api::test_support::{ok, reply, self_signed, serve_http};

        let leaf = self_signed(&["pve.test"]);
        let server = crate::runtime::tokio().block_on(serve_http(&leaf, |r| {
            let path = r.target.split('?').next().unwrap_or_default().to_owned();
            if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2,"agent":1}}"#)
            } else if path.ends_with("/agent/network-get-interfaces") {
                reply(
                    "403 Permission check failed (/vms/101, VM.GuestAgent.Audit)",
                    r#"{"data":null}"#,
                )
            } else if path.ends_with("/config") {
                ok(r#"{"data":{"digest":"abc","name":"web"}}"#)
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }));
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = server.addr.port();
        config.record_trust(proxmox_api::tls::Fingerprint::of_der(&leaf.cert), false);
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(settings, |_| Some(refused()), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![guest_row(
                    proxmox_api::GuestKind::Qemu,
                    101,
                    "web",
                    "running",
                )],
                cx,
            );
        });
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "the session to stop waiting", |cx| {
            !matches!(state_of(&env, 0, cx), NodeState::Waiting { .. })
        });
        let NodeState::Disconnected { reason } = state_of(&env, 0, &mut cx) else {
            panic!("{:?}", state_of(&env, 0, &mut cx));
        };
        assert!(
            reason.contains("Permission check failed (/vms/101, VM.GuestAgent.Audit)"),
            "{reason}"
        );
        assert!(calls_now(&calls).is_empty(), "nothing to connect to");
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.remove("s1", cx));
        cx.run_until_parked();
        crate::runtime::tokio().block_on(server.stop());
    }

    /// M2: "SSH to this guest" in the Summary with no address known and
    /// none to come (no agent, a refusal) shows the why-line as a notice
    /// and opens no session. With an override, or an address clicked, it
    /// opens.
    #[test]
    fn detail_ssh_without_address_shows_why() {
        use crate::guest_addr::AddrFailure;
        use crate::guest_detail::summary::NO_AGENT_TEXT;

        let mut cx = TestAppContext::single();
        let (env, _calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        open_detail(&env, 101, &mut cx);
        let status = |agent: bool| proxmox_api::GuestStatus {
            status: "running".into(),
            uptime: Some(60),
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent,
        };
        let click = |cx: &mut TestAppContext| {
            view(&env, 101, cx).update(cx, |_, cx| cx.emit(GuestDetailEvent::Ssh(None)));
            cx.run_until_parked();
        };
        let notice = |cx: &mut TestAppContext| env.ws.read_with(cx, |ws, _| ws.notice.clone());

        // No agent.
        data(&env, 101, &mut cx).update(&mut cx, |d, cx| {
            d.set_for_test(Some(status(false)), None, cx)
        });
        click(&mut cx);
        assert!(nodes(&env, &mut cx).is_empty(), "no session");
        assert_eq!(notice(&mut cx).as_deref(), Some(NO_AGENT_TEXT));

        // Refused: Proxmox's text.
        let text = "The API token can't do that on pve.test: Permission check failed \
                    (/vms/101, VM.GuestAgent.Audit)";
        env.ws.update(&mut cx, |ws, _| ws.notice = None);
        data(&env, 101, &mut cx).update(&mut cx, |d, cx| {
            d.set_for_test(
                Some(status(true)),
                Some(Err(AddrFailure::Forbidden(text.into()))),
                cx,
            )
        });
        click(&mut cx);
        assert!(nodes(&env, &mut cx).is_empty(), "no session");
        assert_eq!(notice(&mut cx).as_deref(), Some(text));

        // An address clicked is somewhere to go.
        view(&env, 101, &mut cx).update(&mut cx, |_, cx| {
            cx.emit(GuestDetailEvent::Ssh(Some("192.168.1.40".parse().unwrap())))
        });
        cx.run_until_parked();
        assert_eq!(nodes(&env, &mut cx).len(), 1);
    }

    /// M2: with an override set, the Summary's SSH opens even with no
    /// address known.
    #[test]
    fn detail_ssh_with_override_opens() {
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(with_lab(&[]), |_| Some(refused()), &mut cx);
        docker_resources(&env, &mut cx);
        open_detail(&env, 101, &mut cx);
        let status = proxmox_api::GuestStatus {
            status: "running".into(),
            uptime: Some(60),
            cpu: None,
            cpus: Some(2),
            mem: None,
            maxmem: None,
            agent: false,
        };
        data(&env, 101, &mut cx).update(&mut cx, |d, cx| d.set_for_test(Some(status), None, cx));
        let settings = crate::settings::GuestSettings {
            user: None,
            address: Some("10.9.9.9".into()),
        };
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_guest_settings("s1", 101, settings, cx)
        });
        view(&env, 101, &mut cx).update(&mut cx, |_, cx| cx.emit(GuestDetailEvent::Ssh(None)));
        cx.run_until_parked();
        assert_eq!(nodes(&env, &mut cx).len(), 1);
        wait_until(&mut cx, "the override", |_| !calls_now(&calls).is_empty());
        assert_eq!(calls_now(&calls), ["root@10.9.9.9:22"]);
    }

    /// SSH to a guest without its detail tab (the menu): one status,
    /// addresses and config fetch finds the addresses; no tab opens.
    #[test]
    fn ssh_without_tab_fetches_once() {
        use proxmox_api::test_support::{ok, reply, self_signed, serve_http};

        let leaf = self_signed(&["pve.test"]);
        let server = crate::runtime::tokio().block_on(serve_http(&leaf, |r| {
            let path = r.target.split('?').next().unwrap_or_default().to_owned();
            if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2}}"#)
            } else if path.ends_with("/interfaces") {
                ok(r#"{"data":[{"name":"eth0","inet":"192.168.1.40/24"}]}"#)
            } else if path.ends_with("/config") {
                ok(r#"{"data":{"digest":"abc","net0":"name=eth0,ip=10.0.0.5/24"}}"#)
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }));
        let mut config = lab();
        config.host = "127.0.0.1".into();
        config.port = server.addr.port();
        config.record_trust(proxmox_api::tls::Fingerprint::of_der(&leaf.cert), false);
        let mut settings = Settings::default();
        settings.upsert_server(config);
        let mut cx = TestAppContext::single();
        let (env, calls) = open_recording(settings, |_| Some(refused()), &mut cx);
        servers(&env, &mut cx).update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test(
                "s1",
                vec![guest_row(
                    proxmox_api::GuestKind::Lxc,
                    101,
                    "web",
                    "running",
                )],
                cx,
            );
        });
        ssh_to(&env, 101, None, &mut cx);
        wait_until(&mut cx, "both addresses refused", |cx| {
            matches!(state_of(&env, 0, cx), NodeState::Disconnected { .. })
        });
        assert_eq!(
            calls_now(&calls),
            ["root@192.168.1.40:22", "root@10.0.0.5:22"]
        );
        assert!(
            env.ws.read_with(&cx, |ws, _| ws.details.is_empty()),
            "no tab"
        );
        let asked: Vec<String> = server
            .requests()
            .iter()
            .filter(|r| r.target.contains("/lxc/101/"))
            .map(|r| r.target.rsplit('/').next().unwrap().to_owned())
            .collect();
        assert_eq!(asked, ["current", "interfaces", "config"]);
        servers(&env, &mut cx).update(&mut cx, |s, cx| s.remove("s1", cx));
        cx.run_until_parked();
        crate::runtime::tokio().block_on(server.stop());
    }
}
