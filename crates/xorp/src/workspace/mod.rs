//! `Workspace`: the window's root. With no node and no Proxmox server it is
//! the add-server form, full-window; its `SSH only…` link switches to the
//! SSH connect view and that view's `Proxmox server…` link back. Otherwise
//! it is a centre with docks around it. ⌘⇧N opens the add-server form as a
//! centered overlay (Esc closes it); a plain shell's "back to connect" and
//! a host-key reconnect open the connect view there, prefilled. One overlay
//! at a time.
//!
//! The window is a column: the title bar ([`title_bar`]), then the frame
//! (the centre and docks), then the status bar; the full-window form has
//! only the title bar above it. Overlays, menu backdrops and the window's
//! own notice lie over everything below the title bar, so the bar still
//! moves the window while a modal is open.
//!
//! The docks ([`docks`]): left, right and bottom, holding the Resources
//! panel (the sidebar's resource tree), the Terminal panel and the Tasks
//! panel, each movable to any dock from its menu. Resources and Tasks are
//! drawn while a server is configured, Terminal also while a node is open.
//! ⌘B shows or hides the dock holding Resources, ⌘J the bottom dock, ⌘⌥B
//! the right one; ⌘0 shows Resources and focuses it; Esc in Resources
//! focuses the centre, Esc in Tasks gives focus back. Dragging a dock's
//! inner edge resizes it. ⌘⇧Esc maximizes the bottom dock (the centre and
//! side docks are then not drawn) or restores it. The layout is saved on
//! every change (a resize on release). The sidebar observes the servers
//! itself; the workspace's own observer acts (and notifies) only when the
//! first server is added or the last removed. A poll that changes the
//! sidebar's rows still re-renders the workspace (GPUI marks a notified
//! view's ancestors dirty), but Resources and Tasks are embedded cached, so
//! the workspace's other re-renders don't re-render them. A task Xorp
//! started that finishes shows a window notice saying how it ended. A
//! window notice is drawn in the centre's top-right corner, or the
//! window's while the bottom dock is maximized.
//!
//! The Terminal panel (bottom dock by default) is the workspace's own
//! rendering: a tab strip across the nodes (tmux windows as
//! `{host}: {name}`, a plain shell or a status tab as `{host}`, in the
//! order opened), with `+` (⌘T on the active session; with none, the
//! connect overlay) and `⌄` (each open session, for a new window in it, and
//! Connect via SSH…), over the active tab's body. Terminal commands (⌘T,
//! ⌘W, ⌘D, ⌘⇧D, ⌘⌥arrows, ⌘R, ⌘⇧E) bind in the panel, so they act only
//! while it has focus; Esc there always goes to the shell. ⌘1–⌘9 and
//! ⌘⇧[ ] select a Terminal tab from anywhere, showing and focusing the
//! panel. ⌃` focuses the Terminal panel (showing it), or, from inside it,
//! the centre (restoring a maximized bottom dock first). Hiding the panel,
//! or moving it, never closes or disconnects a session.
//!
//! The centre ([`overview`]) is the overview of the row selected in
//! Resources: a click or an arrow shows it at once, focus staying in
//! Resources. A guest row shows its detail view ([`GuestDetail`]), a node
//! row its node page ([`NodeDetail`]), a server row its cluster health
//! ([`ServerHealth`]), a storage pool row the node page in pool mode, a node's
//! Storage folder its pools ([`StorageGroup`]). Overviews are made on first
//! selection and cached while the app runs, so a guest's section and
//! unsaved Config edits, and a node's chart range, survive selecting
//! another row (nothing is sent). A removed server's overviews are
//! dropped; a reset server's (another endpoint) are kept, their data
//! refetched (Ruling G). Only the shown one polls, none while the window
//! is hidden or the bottom dock is maximized. With nothing selected the
//! first server's row is; the selection is saved in the layout and restored
//! once its row exists. ⌘I (or a row menu's Open details) selects the row
//! and focuses its overview; a guest clicked in a node's who list selects
//! its row (opening its node), and a problem or node clicked on a
//! server's page selects its row if it exists. ⌘⇧R refreshes the focused
//! overview. With no server but
//! a session open, the centre offers Add server…. The centre has no tabs,
//! and ⌘W never closes or hides an overview.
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
//! Enter on a node row opens or focuses its shell; Enter on a guest row is
//! its SSH, as the menu's. Either shows the Terminal panel and focuses the
//! session.
//!
//! SSH to a guest (Enter, its menu item, its Summary's button or an
//! address's SSH) opens or focuses the guest's own session
//! ([`NodeOrigin::Guest`], labelled with its name, its tree row marked
//! while open). Its address is resolved as it connects: the override, else
//! the address clicked (this connect only, never saved), else its
//! overview's ranked addresses, or one status, addresses and config fetch
//! when there is no overview; with none it waits. A network failure moves
//! on to the next address; an auth failure offers "Change user…". It logs
//! in as the guest's user (root by default), and is saved and restored like
//! a tree node.
//!
//! The open nodes' host inputs are saved (`Settings::open_nodes`, in the
//! order opened; an M5 file's detail entries are skipped and dropped)
//! whenever a node is added or closed, never on quit, and reopened on
//! launch: each restored node shows its status tab ("Connecting to …") and
//! connects in the background, all at once. One that fails says why
//! there, with Reconnect and Remove; one stopped by its host key reconnects
//! through the connect overlay, whose prompt confirms it.
//!
//! The Terminal panel's body below its tab strip is measured at layout, in
//! cells, and every node's tmux client is sized to it (`set_client_size`),
//! only while the panel is shown (its dock visible, it the dock's shown
//! panel, the window on screen): on a window resize, a dock resize, a move
//! to another dock (once, there) and the panel being shown again (once, at
//! its size then). While it isn't shown the last size stands. Never from
//! node or tmux events, so another tmux client's resize cannot start a
//! ping-pong.
//!
//! Focus goes to one of two places, whichever focus last entered or whose
//! tab was last activated: the Terminal panel's active tab (its window's
//! focused pane, tmux's active pane on attach and for a new window, then
//! the user's choice; the plain shell; or the status body), or the centre
//! (the shown overview's own focus, else the centre itself). It moves only
//! when that target changes (tab switch, pane created or closed, overlay
//! closed), so it never fights a find bar or a prompt inside a tab. A
//! launch with no session to reopen starts in Resources, else the centre.
//!
//! A tmux window's panes are drawn at their tmux layout rects with the
//! dividers in the gaps between (`window_view`). ⌘D / ⌘⇧D ask tmux to split
//! the focused pane, ⌘⌥arrows and clicks move focus (and tmux's active pane),
//! and dragging a divider sends `resize-pane`; the picture changes only when
//! tmux reports the new layout.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Bounds, Context, CursorStyle, DispatchPhase, Entity, FocusHandle, Focusable,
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
use crate::dock::{DockLayout, DockSide, PanelId};
use crate::guest_addr::{
    AddrFailure, AddrState, GuestAddr, addr_state, config_addrs, ssh_candidates,
};
use crate::guest_detail::summary::why_line;
use crate::guest_detail::view::detail_label;
use crate::guest_detail::{DetailData, GuestDetail, GuestDetailEvent};
use crate::health::data::HealthData;
use crate::health::view::{ServerHealth, ServerHealthEvent};
use crate::host_key_prompt::{HostKeyPrompt, PromptEvent};
use crate::keymap::{
    AddServer as AddServerAction, CENTRE_CONTEXT, CancelConnect, ClosePane, ContainerShell,
    FocusDown, FocusLeft, FocusRight, FocusSidebar, FocusTerminal, FocusUp, NewTab, NextTab,
    PrevTab, Reconnect, SelectTab1, SelectTab2, SelectTab3, SelectTab4, SelectTab5, SelectTab6,
    SelectTab7, SelectTab8, SelectTab9, SplitDown, SplitRight, TERMINAL_PANEL_CONTEXT,
    ToggleBottomDock, ToggleMaximizeBottom, ToggleResourcesDock, ToggleRightDock,
    ToggleThemePicker, WORKSPACE_CONTEXT,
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
use crate::storage_group::{StorageGroup, StorageGroupEvent};
use crate::tab_bar::{
    NodeTabs, TAB_BAR_HEIGHT, TabKey, TabView, render_tab_bar, retarget, select_tab, step_tab,
    tab_order, without_node,
};
use crate::tasks::finish_notice;
use crate::tasks_panel::{TasksPanel, TasksPanelEvent};
use crate::terminal::{CellMetrics, TerminalPane, cell_metrics, size_for_bounds};
use crate::theme::ActiveThemeExt;
use crate::theme::global::{
    ThemeNotices, ThemeState, preview, set_setting, set_system_appearance, take_theme_notices,
};
use crate::theme::picker::{ThemePicker, ThemePickerEvent};
use crate::tree::RowKey;
use crate::tree_shell::{
    CHANGE_USER, GuestHost, GuestInfo, NodeOrigin, Primary, QueueStep, Removal, START_GUEST_FIRST,
    StartWait, WaitStep, forget_waits, guest_hosts, guest_name, guest_waiting_text,
    no_address_text, primary_action, prompt_cancelled, queued_step, removal_plan, restore_list,
    start_begun, start_finished, tree_containers, wait_step, waiting_text,
};
use crate::window_view::{
    Direction, ResizeThrottle, cell_bounds, closest_pane, divider_rect, drag_to_cells, neighbor,
    pane_bounds,
};

mod details;
mod docks;
mod guests;
mod overview;
mod server_admin;
mod status_bar;
mod terminal;
mod title_bar;

use docks::{DockDrag, PanelMenuState};
use guests::GuestFetch;
use overview::Overviews;
#[cfg(test)]
use overview::{NO_SERVER_TEXT, Overview, SELECTION_SAVE_DELAY};
use server_admin::RetrustPrompt;
use terminal::{DividerDrag, NodeEntry, PickerState, SessionMenuState};
#[cfg(test)]
use title_bar::STATUS_BAR_HEIGHT;
use title_bar::TITLE_BAR_HEIGHT;

pub const APP_TITLE: &str = "Xorp";
const OVERLAY_WIDTH: f32 = 620.;
const OVERLAY_HEIGHT: f32 = 500.;
const ADD_SERVER_HEIGHT: f32 = 600.;
const PICKER_HEIGHT: f32 = 480.;
const SSH_ADDRESS_HEIGHT: f32 = 170.;
/// The veil over a split window's other panes, in the background color.
const INACTIVE_VEIL_ALPHA: f32 = 0.25;
/// How long a notice (a failed ⌘T or ⌘D, a failed power action) stays up.
const NOTICE_DURATION: Duration = Duration::from_secs(4);
/// A waiting guest session without its overview's addresses asks the
/// server for them at most this often (a user's SSH asks at once).
const GUEST_FETCH_EVERY: Duration = Duration::from_secs(10);

pub use crate::tree_shell::host_key;

/// Where the workspace's own focus moves go: the Terminal panel's active
/// tab, or the centre. Follows focus entering either, the tab last
/// activated, and Esc in Resources (the centre).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
    Terminal,
    Centre,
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
    /// The open sessions, in the order opened: the Terminal panel's tabs'
    /// groups, and the order saved.
    nodes: Vec<NodeEntry>,
    /// The centre: the selected row's overview, and the overviews made so
    /// far.
    overviews: Overviews,
    /// The saved selection, until its row exists (the first server stands
    /// in meanwhile) or the user selects another.
    pending_selection: Option<RowKey>,
    /// The selection's save, waiting for the selection to settle.
    _selection_save: Option<Task<()>>,
    /// Tests: how many times the layout was written.
    #[cfg(test)]
    layout_saves: std::cell::Cell<usize>,
    /// The window is on screen (GPUI's visibility): an overview polls only
    /// while shown and this holds.
    window_visible: bool,
    _visibility: Option<Subscription>,
    /// Theme notices raised later than this window's creation.
    _theme_notices: Option<Subscription>,
    /// macOS light/dark changes, which re-resolve the theme.
    _appearance: Option<Subscription>,
    /// The window becoming active or inactive: the title bar's colour.
    _activation: Option<Subscription>,
    /// A press on the title bar's empty area: the next drag moves the
    /// window.
    title_drag: bool,
    /// The title bar's server name, as last laid out: its menu's anchor.
    title_server_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The Terminal panel's tabs: every node's windows, plain shell or
    /// status tab.
    order: Vec<TabKey>,
    /// Index into `order`.
    active: Option<usize>,
    /// Where focus goes when the workspace moves it.
    zone: Zone,
    /// The Terminal panel's body, holding its tab strip and active tab.
    terminal_focus: FocusHandle,
    /// The centre, and the empty centre's own focus.
    centre_focus: FocusHandle,
    _focus_in: Vec<Subscription>,
    /// Full-window with no nodes and no servers, else the open overlay.
    overlay: Option<Overlay>,
    /// The status body's (or the empty Terminal panel's), so a status tab
    /// can hold keyboard focus.
    status_focus: FocusHandle,
    /// What focus was last moved to; focus moves again only when the active
    /// tab's target differs.
    last_target: Option<FocusHandle>,
    /// The Terminal panel's body below its tab strip, in cells, as last
    /// laid out.
    content_size: Option<TermSize>,
    /// Whether the Terminal panel was shown (`terminal_shown`) at the last
    /// check.
    terminal_was_shown: bool,
    /// The panel was shown, or moved, since tmux was last sized: the next
    /// measure sends its size even if unchanged.
    resize_pending: bool,
    /// The divider being dragged, if any.
    drag: Option<DividerDrag>,
    /// The container picker overlay. Never open with `overlay` (one overlay
    /// at a time).
    picker: Option<PickerState>,
    /// The ⌘K ⌘T theme picker. Never open with another modal.
    theme_picker: Option<ThemePickerState>,
    /// The ⌘↩ action menu. Never open with `overlay` or `picker`.
    menu: Option<MenuState>,
    /// A window-wide notice (a failed power action), until `_notice_timer`
    /// clears it. Shown instead of the active node's while up.
    notice: Option<String>,
    _notice_timer: Option<Task<()>>,
    /// The configured Proxmox servers, polled while the app runs.
    servers: Entity<Servers>,
    /// Whether any server is configured, as last seen: the only thing about
    /// the servers the workspace itself draws (the sidebar follows the rest).
    has_servers: bool,
    _servers_observe: Option<Subscription>,
    _servers_events: Subscription,
    /// The Resources panel: the resource tree.
    sidebar: Entity<Sidebar>,
    _sidebar_events: Subscription,
    /// The Tasks panel.
    tasks_panel: Entity<TasksPanel>,
    _tasks_events: Subscription,
    /// The Tasks panel's running count as last drawn in its tab.
    tasks_running: usize,
    _tasks_observe: Option<Subscription>,
    /// Which panel is in which dock, and the docks' sizes and visibility.
    /// Saved as `Settings::layout` on every change.
    layout: DockLayout,
    /// The dock being resized, if one is.
    dock_drag: Option<DockDrag>,
    /// A panel's menu (Dock left / right / bottom). Never open with another
    /// modal.
    panel_menu: Option<PanelMenuState>,
    /// The Terminal panel's `⌄` menu. Never open with another modal.
    session_menu: Option<SessionMenuState>,
    /// Containers started by "Start and enter", entered once their Start
    /// task ends OK.
    start_waits: Vec<StartWait>,
    /// "Trust new certificate…"'s prompt. Never open with another modal.
    retrust: Option<RetrustPrompt>,
    /// The pinned probe after Trust, for this server, until it answers.
    retrust_check: Option<(String, Task<()>)>,
    /// The settings file every save goes to; `None`: nothing is saved.
    settings_path: Option<PathBuf>,
    /// The certificate problem each server's notice last told of: the same
    /// one again (each retry hits it) isn't told twice. Forgotten once the
    /// server polls fine.
    cert_notified: HashMap<String, CertProblem>,
    /// Each guest's one-shot address fetch (its SSH session has no
    /// overview's addresses to go by): when it was sent, and the request while
    /// in flight.
    guest_fetches: HashMap<(String, u32), GuestFetch>,
}

/// The open theme picker; focus goes back to `return_focus` when it closes.
struct ThemePickerState {
    view: Entity<ThemePicker>,
    return_focus: Option<FocusHandle>,
    _events: Subscription,
}

/// The open action menu, for the row `key`, anchored at `anchor` (window
/// coordinates).
struct MenuState {
    view: Entity<ActionMenu>,
    key: RowKey,
    anchor: Point<Pixels>,
    /// Where focus goes when the menu closes; none: the sidebar (or, if it
    /// is gone, the active tab). Set when opened from the title bar.
    return_focus: Option<FocusHandle>,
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
        let layout = DockLayout::from_settings(&saved.layout);
        let width = px(layout.size(DockSide::Left, 0.));
        let sidebar = cx.new(|cx| Sidebar::new(servers.clone(), width, cx));
        let sidebar_events = cx.subscribe_in(&sidebar, window, Self::on_sidebar_event);
        let tasks_panel = cx.new(|cx| TasksPanel::new(servers.clone(), cx));
        let tasks_events = cx.subscribe_in(&tasks_panel, window, Self::on_tasks_event);
        let tasks_running = tasks_panel.read(cx).running_count();
        let has_servers = servers.read(cx).iter().next().is_some();
        let servers_events = cx.subscribe_in(&servers, window, Self::on_servers_event);
        let mut ws = Self {
            nodes: Vec::new(),
            overviews: Overviews::new(),
            pending_selection: saved.layout.selection.clone(),
            _selection_save: None,
            #[cfg(test)]
            layout_saves: Default::default(),
            window_visible: true,
            _visibility: None,
            _theme_notices: None,
            _appearance: None,
            _activation: None,
            title_drag: false,
            title_server_bounds: Rc::default(),
            order: Vec::new(),
            active: None,
            zone: Zone::Terminal,
            terminal_focus: cx.focus_handle(),
            centre_focus: cx.focus_handle(),
            _focus_in: Vec::new(),
            overlay: None,
            status_focus: cx.focus_handle(),
            last_target: None,
            content_size: None,
            terminal_was_shown: false,
            resize_pending: false,
            drag: None,
            picker: None,
            theme_picker: None,
            menu: None,
            notice: None,
            _notice_timer: None,
            servers,
            has_servers,
            _servers_observe: None,
            _servers_events: servers_events,
            sidebar,
            _sidebar_events: sidebar_events,
            tasks_panel,
            _tasks_events: tasks_events,
            tasks_running,
            _tasks_observe: None,
            layout,
            dock_drag: None,
            panel_menu: None,
            session_menu: None,
            start_waits: Vec::new(),
            retrust: None,
            retrust_check: None,
            settings_path,
            cert_notified: HashMap::new(),
            guest_fetches: HashMap::new(),
        };
        ws.sync_sidebar(cx);
        // The Tasks tab's count is drawn here: redraw when it changes.
        ws._tasks_observe = Some(cx.observe(&ws.tasks_panel, |ws, panel, cx| {
            let running = panel.read(cx).running_count();
            if running != ws.tasks_running {
                ws.tasks_running = running;
                cx.notify();
            }
        }));
        // Theme notices: any raised before this window opened (an unknown
        // theme at startup), then each as it comes.
        ws.show_theme_notices(cx);
        ws._theme_notices = Some(cx.observe_global::<ThemeNotices>(|ws, cx| {
            ws.show_theme_notices(cx);
        }));
        ws._appearance = Some(cx.observe_window_appearance(window, |_, window, cx| {
            set_system_appearance(window.appearance().into(), cx);
        }));
        ws._activation = Some(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        // A hidden window (minimised, fully covered) polls no overview and
        // sizes no tmux client.
        ws._visibility = Some(
            cx.observe_window_visibility(window, |ws, visibility, _, cx| {
                ws.window_visible = visibility.is_visible();
                ws.sync_overview_visibility(cx);
                ws.sync_terminal_shown(cx);
            }),
        );
        // Focus entering the Terminal panel or the centre makes it the
        // place the workspace's focus moves go, and its target the one
        // already focused (so a find bar or a field inside keeps focus).
        let terminal_focus = ws.terminal_focus.clone();
        let centre_focus = ws.centre_focus.clone();
        ws._focus_in = vec![
            cx.on_focus_in(&terminal_focus, window, |ws, _, cx| {
                ws.zone = Zone::Terminal;
                ws.last_target = ws.focus_target(cx);
            }),
            cx.on_focus_in(&centre_focus, window, |ws, _, cx| {
                ws.zone = Zone::Centre;
                ws.last_target = ws.focus_target(cx);
            }),
            // A press on a bare spot of the panel (its strip, a banner,
            // the pixels beside the panes) focuses the panel div itself:
            // hand focus on to its active tab.
            cx.on_focus(&terminal_focus, window, |ws, window, cx| {
                ws.zone = Zone::Terminal;
                ws.focus_active(true, window, cx);
            }),
            // Likewise a bare spot of the centre, while the shown overview
            // has a focus of its own (the centre's own is the no-server page's).
            cx.on_focus(&centre_focus, window, |ws, window, cx| {
                ws.zone = Zone::Centre;
                if ws.centre_target(cx) != ws.centre_focus {
                    ws.focus_active(true, window, cx);
                }
            }),
        ];
        // Only the first server added or the last removed changes what the
        // workspace draws. The last one removed with no node open: the
        // full-window form.
        ws._servers_observe =
            Some(
                cx.observe_in(&ws.servers, window, |ws, servers, window, cx| {
                    let has_servers = servers.read(cx).iter().next().is_some();
                    if has_servers == ws.has_servers {
                        // The title bar's breadcrumb reads the servers (a
                        // guest renamed or moved by a poll); the sidebar is
                        // cached, so nothing else redraws it.
                        cx.notify();
                        return;
                    }
                    // Asked before the sidebar and tasks panel go from the
                    // frame.
                    let sidebar_focused = ws.sidebar.focus_handle(cx).contains_focused(window, cx)
                        || ws.tasks_panel.focus_handle(cx).contains_focused(window, cx);
                    ws.has_servers = has_servers;
                    ws.sync_sidebar(cx);
                    ws.sync_terminal_shown(cx);
                    ws.ensure_selection(window, cx);
                    // Whether the centre (and the bottom dock's maximize)
                    // is drawn follows the servers too.
                    ws.sync_overview_visibility(cx);
                    if ws.full_window() && ws.overlay.is_none() {
                        ws.drop_theme_picker(cx);
                        ws.overlay = Some(ws.add_server_view(window, cx));
                    }
                    if !has_servers && sidebar_focused {
                        ws.focus_active(true, window, cx);
                    }
                    cx.notify();
                }),
            );
        // A repeated host comes back once, a removed server's sessions not
        // at all, an M5 detail tab never: checked against the servers of
        // this same settings snapshot.
        let restored = restore_list(&saved);
        let dropped = restored.len() != saved.open_nodes.len();
        let servers = ws.servers.clone();
        // The saved selection if its row is there already, else the first
        // server's until it is.
        ws.apply_pending_selection(window, cx);
        ws.ensure_selection(window, cx);
        if restored.is_empty() {
            if ws.full_window() {
                ws.overlay = Some(ws.add_server_view(window, cx));
            } else {
                // No session: not the empty Terminal panel but Resources,
                // else the centre.
                ws.zone = Zone::Centre;
                if ws.panel_shown(PanelId::Resources) {
                    let handle = ws.sidebar.focus_handle(cx);
                    window.focus(&handle, cx);
                } else {
                    ws.focus_active(true, window, cx);
                }
            }
        } else {
            for origin in restored {
                let node = match &origin {
                    NodeOrigin::Ssh { host } => {
                        let host = host.clone();
                        cx.new(|cx| NodeSession::restore(host, window, cx))
                    }
                    // Waits for its addresses; opens without a host key
                    // prompt.
                    NodeOrigin::Guest { server, vmid } => {
                        let name = servers.read(cx).guest_name(server, *vmid);
                        let name = guest_name(name.as_deref(), *vmid);
                        let reason = guest_waiting_text(&name);
                        cx.new(|_| NodeSession::guest_waiting(origin, name, reason))
                    }
                    // Waits for its server's data; opens without a host key
                    // prompt, like an SSH node restored.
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
        ws.sync_terminal_shown(cx);
        ws
    }

    /// No session and no server: the form fills the window and can't be
    /// closed.
    fn full_window(&self) -> bool {
        !self.has_tabs() && !self.has_servers
    }

    /// Any session is open (the Terminal panel has a tab).
    fn has_tabs(&self) -> bool {
        !self.nodes.is_empty()
    }

    // ---- sidebar ----

    fn sidebar_shown(&self) -> bool {
        self.panel_shown(PanelId::Resources)
    }

    /// Tells the sidebar whether it is drawn, so a hidden one skips its
    /// rebuilds, and its side dock's width.
    fn sync_sidebar(&mut self, cx: &mut Context<Self>) {
        let shown = self.sidebar_shown();
        let width = match self.layout.dock_of(PanelId::Resources) {
            DockSide::Bottom => None,
            side => Some(px(self.layout.size(side, 0.))),
        };
        self.sidebar.update(cx, |s, cx| {
            s.set_shown(shown, cx);
            if let Some(width) = width {
                s.set_width(width, cx);
            }
        });
    }

    /// ⌘0: shows Resources if hidden and focuses it. Not over an overlay.
    fn focus_sidebar(&mut self, _: &FocusSidebar, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_servers || self.modal_open() {
            return;
        }
        self.update_layout(|l| l.show_panel(PanelId::Resources), cx);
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
            // The user's choice: a saved one no longer waits to apply.
            SidebarEvent::Selected(key) => {
                self.pending_selection = None;
                self.select(Some(key.clone()), window, cx);
            }
            SidebarEvent::Escape => {
                self.zone = Zone::Centre;
                self.focus_active(true, window, cx);
                self.update_title(window, cx);
            }
            SidebarEvent::Menu(key, anchor) => self.open_menu(key.clone(), *anchor, window, cx),
            SidebarEvent::Primary(key) => self.primary(key, window, cx),
            SidebarEvent::Details(key) => self.show_overview(key, window, cx),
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
        // Each shows the Terminal panel and focuses the session it opens.
        match primary {
            Primary::Shell { server, node } => {
                self.open_tree_node(&server, &node, window, cx);
            }
            Primary::Ssh { server, vmid } => self.ssh_to_guest(&server, vmid, None, window, cx),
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

    /// Activates the node's first tab and gives it focus, showing the
    /// Terminal panel if it is hidden.
    fn show_node(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_node(index, window, cx);
        self.show_terminal(true, window, cx);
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
        self.drop_theme_picker(cx);
        self.close_menus();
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
            // Deferred: the connect asks the workspace whether the host is
            // already open, which it can't while this update holds it.
            let view = view.downgrade();
            let host = host.to_owned();
            window.defer(cx, move |window, cx| {
                let _ = view.update(cx, |view, cx| view.connect_to(&host, window, cx));
            });
        }
    }

    // ---- tasks panel ----

    fn on_tasks_event(
        &mut self,
        _: &Entity<TasksPanel>,
        event: &TasksPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TasksPanelEvent::Escape => self.focus_from_dock(window, cx),
        }
    }

    /// An overlay, the container or theme picker, the action menu, a panel
    /// menu, the session menu or the changed-certificate prompt is open.
    fn modal_open(&self) -> bool {
        self.overlay.is_some()
            || self.picker.is_some()
            || self.theme_picker.is_some()
            || self.menu.is_some()
            || self.panel_menu.is_some()
            || self.session_menu.is_some()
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
        self.open_menu_returning(key, anchor, None, window, cx);
    }

    /// `open_menu`, with focus going back to `return_focus` on close (none:
    /// the sidebar).
    pub(super) fn open_menu_returning(
        &mut self,
        key: RowKey,
        anchor: Point<Pixels>,
        return_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some()
            || self.picker.is_some()
            || self.theme_picker.is_some()
            || self.retrust.is_some()
            || self.panel_menu.is_some()
            || self.session_menu.is_some()
        {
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
            return_focus,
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

    /// Closes the menu and gives focus back to where it was opened from, or
    /// the sidebar (or, if it is gone, the active tab).
    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.menu.take() else {
            return;
        };
        match menu.return_focus {
            Some(handle) => window.focus(&handle, cx),
            None => self.focus_sidebar_or_active(window, cx),
        }
        cx.notify();
    }

    /// Drops the action menu, the panel menu and the session menu without
    /// moving focus: for an overlay about to open in their place (one at a
    /// time).
    fn close_menus(&mut self) {
        self.menu = None;
        self.panel_menu = None;
        self.session_menu = None;
    }

    // ---- theme picker ----

    /// ⌘K ⌘T: the theme picker, focused, after closing any menu. Not over
    /// another overlay; over itself, it goes back as Esc does.
    fn toggle_theme_picker(
        &mut self,
        _: &ToggleThemePicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.theme_picker.is_some() {
            preview(None, cx);
            self.close_theme_picker(window, cx);
            return;
        }
        if self.overlay.is_some() || self.picker.is_some() || self.retrust.is_some() {
            return;
        }
        // Asked before the menus close and the picker takes focus.
        let return_focus = self.focus_before_menus(window, cx);
        self.close_menus();
        let view = cx.new(|cx| ThemePicker::new(window, cx));
        let events = cx.subscribe_in(&view, window, Self::on_theme_picker_event);
        self.theme_picker = Some(ThemePickerState {
            view,
            return_focus,
            _events: events,
        });
        cx.notify();
    }

    fn on_theme_picker_event(
        &mut self,
        _: &Entity<ThemePicker>,
        event: &ThemePickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let ThemePickerEvent::Confirmed(name) = event {
            self.keep_theme(name, cx);
        }
        preview(None, cx);
        self.close_theme_picker(window, cx);
    }

    /// Saves `name` into the setting's slot for the appearance in force
    /// (keeping the rest of the file) and makes it the setting.
    fn keep_theme(&self, name: &str, cx: &mut Context<Self>) {
        let Some(state) = cx.try_global::<ThemeState>() else {
            return;
        };
        let system = state.system;
        let mut setting = state.setting.with_choice(name, system);
        if let Some(path) = &self.settings_path {
            match settings::Settings::load(path) {
                Ok(mut saved) => {
                    saved.set_theme_choice(name, system);
                    // What the next launch will read.
                    setting = saved.theme.clone();
                    if let Err(e) = saved.save(path) {
                        eprintln!("xorp: could not save {}: {e}", path.display());
                    }
                }
                Err(e) => eprintln!("xorp: not saving the theme: {e}"),
            }
        }
        set_setting(setting, cx);
    }

    /// Where focus was before any open menu took it (a menu's own focus
    /// is about to go), else where it is.
    fn focus_before_menus(&self, window: &Window, cx: &App) -> Option<FocusHandle> {
        if let Some(menu) = &self.panel_menu {
            return menu.return_focus.clone();
        }
        if let Some(menu) = &self.session_menu {
            return menu.return_focus.clone();
        }
        if let Some(menu) = &self.menu {
            // Where closing the action menu would put it.
            if menu.return_focus.is_some() {
                return menu.return_focus.clone();
            }
            return self.sidebar_shown().then(|| self.sidebar.focus_handle(cx));
        }
        window.focused(cx)
    }

    /// Closes the theme picker, giving focus back to where it was.
    fn close_theme_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.theme_picker.take() else {
            return;
        };
        match picker.return_focus {
            Some(handle) => window.focus(&handle, cx),
            None => self.focus_active(true, window, cx),
        }
        cx.notify();
    }

    /// Drops the theme picker without moving focus, back on the theme from
    /// before: for an overlay about to open in its place.
    fn drop_theme_picker(&mut self, cx: &mut Context<Self>) {
        if self.theme_picker.take().is_some() {
            preview(None, cx);
        }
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
            (MenuItem::OpenDetails, RowKey::Guest { .. } | RowKey::Node { .. }) => {
                self.show_overview(key, window, cx)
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
            (MenuItem::Shell, RowKey::Node { server, node }) => {
                self.open_tree_node(server, node, window, cx);
            }
            (MenuItem::SetSshAddress, RowKey::Node { server, node }) => {
                self.open_address_form(server, node, window, cx)
            }
            _ => {}
        }
    }

    /// Drains the waiting theme notices into the window notice, one per
    /// line.
    fn show_theme_notices(&mut self, cx: &mut Context<Self>) {
        let notices = take_theme_notices(cx);
        if !notices.is_empty() {
            self.show_window_notice(notices.join("\n"), cx);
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
                self.update_layout(|l| l.show_panel(PanelId::Resources), cx);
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

    /// Saves the open sessions, in the order opened, for the next launch.
    fn save_open_nodes(&self, cx: &App) {
        if let Some(path) = &self.settings_path {
            save_open_nodes(path, &self.open_entries(cx));
        }
    }

    /// The open sessions as saved, in the order opened.
    fn open_entries(&self, cx: &App) -> Vec<settings::OpenNode> {
        self.nodes
            .iter()
            .map(|e| e.node.read(cx).origin.open_node())
            .collect()
    }

    /// What each session contributes to the Terminal panel's tabs.
    fn node_tabs(&self, cx: &App) -> Vec<NodeTabs> {
        self.nodes
            .iter()
            .map(|entry| {
                let node = entry.node.read(cx);
                match &node.state {
                    NodeState::Plain { .. } if node.plain_shell().is_some() => NodeTabs::Plain,
                    NodeState::Plain { .. } | NodeState::Ended { .. } => NodeTabs::Status,
                    _ if !entry.show_windows => NodeTabs::Status,
                    _ => {
                        NodeTabs::Windows(node.windows().iter().map(|w| (w.id, w.index)).collect())
                    }
                }
            })
            .collect()
    }

    /// Recomputes the Terminal panel's tabs; the active one follows
    /// [`retarget`]. `map` renumbers old keys (a removed node's are `None`).
    fn rebuild(
        &mut self,
        map: impl Fn(TabKey) -> Option<TabKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let order = tab_order(&self.node_tabs(cx));
        let old = std::mem::replace(&mut self.order, order);
        self.active = match self.active {
            Some(active) => retarget(&old, &self.order, active, &map),
            None => (!self.order.is_empty()).then_some(0),
        };
        self.after_change(window, cx);
    }

    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_title(window, cx);
        self.sync_terminal_shown(cx);
        self.focus_active(false, window, cx);
        cx.notify();
    }

    /// The Terminal panel's active tab.
    fn active_key(&self) -> Option<TabKey> {
        self.active.and_then(|i| self.order.get(i).cloned())
    }

    /// Makes `key` the Terminal panel's active tab, and the panel where
    /// focus goes.
    fn activate(&mut self, key: TabKey, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(i) = self.order.iter().position(|k| *k == key) {
            self.active = Some(i);
            self.zone = Zone::Terminal;
            self.after_change(window, cx);
        }
    }

    /// The Terminal panel's tab `i`.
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
            TabKey::Plain { .. } | TabKey::Status { .. } => node.label().to_owned(),
        }
    }

    /// The SSH connect view, with `host` in its input if given.
    fn open_connect(&mut self, host: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        self.drop_theme_picker(cx);
        self.close_menus();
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
        self.drop_theme_picker(cx);
        self.close_menus();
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

    /// Terminal tab and pane actions are inert while an overlay is open.
    fn tabs_live(&self) -> bool {
        !self.modal_open() && !self.order.is_empty()
    }

    /// ⌘⇧N. Not over the container picker or the changed-certificate
    /// prompt (one overlay at a time).
    fn add_server_action(
        &mut self,
        _: &AddServerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.picker.is_none() && self.theme_picker.is_none() && self.retrust.is_none() {
            self.open_add_server(window, cx);
        }
    }

    /// Esc in the connect view with nothing of its own to cancel.
    fn cancel_connect(&mut self, _: &CancelConnect, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
    }

    /// Whether Terminal tab `key`'s node is not attached: its tab is muted.
    fn tab_dimmed(&self, key: &TabKey, cx: &App) -> bool {
        key.node().is_some_and(|node| {
            !matches!(
                self.nodes[node].node.read(cx).state,
                NodeState::Attached | NodeState::Plain { .. }
            )
        })
    }

    /// The window's layout under any overlay: `main` in the centre, the
    /// left and right docks beside it and the bottom dock below it, each
    /// with its resize handle. A dock draws only the panels it has
    /// something for (see `drawn_panels`); Resources and Tasks are cached,
    /// re-rendered only when they notify.
    fn frame(
        &self,
        main: Option<gpui::AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let height = self.frame_height(window);
        let mut handle = |ws: &Self, side, cx: &mut Context<Self>| {
            ws.render_dock(side, window, cx)
                .map(|dock| (dock, ws.dock_handle(side, ws.layout.size(side, height), cx)))
        };
        let (left, left_handle) = handle(self, DockSide::Left, cx).unzip();
        let (right, right_handle) = handle(self, DockSide::Right, cx).unzip();
        let (bottom, bottom_handle) = handle(self, DockSide::Bottom, cx).unzip();
        // Maximized, there is no inner edge to drag.
        let bottom_handle = bottom_handle.filter(|_| !self.maximized());
        let centre_bg = cx.theme().colors.editor_background;
        // Between the title bar and the status bar.
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .children(left)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .children(main.map(|main| {
                        div()
                            .debug_selector(|| "centre".into())
                            // Zed's main pane: the editor's colour, not the
                            // window's `background` behind everything.
                            .bg(centre_bg)
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .child(main)
                    }))
                    .children(bottom)
                    .children(bottom_handle),
            )
            .children(right)
            .children(left_handle)
            .children(right_handle)
            .children(self.dock_drag_tracker(cx))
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

    fn overlay(
        &self,
        id: &'static str,
        height: f32,
        child: impl IntoElement,
        cx: &App,
    ) -> impl IntoElement {
        let c = &cx.theme().colors;
        div()
            .id(id)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            // A scrim that dims the window behind; no role for it.
            .bg(gpui::black().opacity(0.45))
            .occlude()
            .child(
                div()
                    .w(px(OVERLAY_WIDTH))
                    .h(px(height))
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(c.border)
                    // The frame paints the body. A child must not paint its own
                    // background: clipping is rectangular, so its square corners
                    // would show outside this rounded border.
                    .bg(c.surface_background)
                    .shadow_lg()
                    .child(child),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .key_context(WORKSPACE_CONTEXT)
            .on_action(cx.listener(Self::add_server_action))
            .on_action(cx.listener(Self::cancel_connect))
            .on_action(cx.listener(|ws, _: &PrevTab, w, cx| ws.step(false, w, cx)))
            .on_action(cx.listener(|ws, _: &NextTab, w, cx| ws.step(true, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab1, w, cx| ws.select_tab_n(1, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab2, w, cx| ws.select_tab_n(2, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab3, w, cx| ws.select_tab_n(3, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab4, w, cx| ws.select_tab_n(4, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab5, w, cx| ws.select_tab_n(5, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab6, w, cx| ws.select_tab_n(6, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab7, w, cx| ws.select_tab_n(7, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab8, w, cx| ws.select_tab_n(8, w, cx)))
            .on_action(cx.listener(|ws, _: &SelectTab9, w, cx| ws.select_tab_n(9, w, cx)))
            .on_action(
                cx.listener(|ws, _: &ToggleResourcesDock, w, cx| ws.toggle_resources_dock(w, cx)),
            )
            .on_action(cx.listener(|ws, _: &ToggleBottomDock, w, cx| {
                ws.toggle_dock(DockSide::Bottom, w, cx)
            }))
            .on_action(
                cx.listener(|ws, _: &ToggleRightDock, w, cx| {
                    ws.toggle_dock(DockSide::Right, w, cx)
                }),
            )
            .on_action(
                cx.listener(|ws, _: &ToggleMaximizeBottom, w, cx| ws.toggle_maximize_bottom(w, cx)),
            )
            .on_action(cx.listener(Self::focus_sidebar))
            .on_action(cx.listener(Self::focus_terminal))
            .on_action(cx.listener(Self::toggle_theme_picker))
            .bg(theme.colors.background)
            .text_color(theme.colors.text)
            .text_size(px(14.));

        if self.full_window() {
            // The notice over the form: a theme notice at first launch.
            return root
                .child(self.title_bar(window, cx))
                .children(
                    self.overlay
                        .as_ref()
                        .map(|o| div().flex_1().min_h_0().w_full().child(o.view())),
                )
                .children(self.window_notice(cx).map(below_title_bar));
        }
        // Maximized, the bottom dock is all there is: no centre.
        let centre = (!self.maximized()).then(|| self.centre(cx));
        // The centre draws the window's notice; maximized, the window does.
        let notice = self.maximized().then(|| self.window_notice(cx)).flatten();
        root.child(self.title_bar(window, cx))
            .child(self.frame(centre, window, cx))
            .child(self.status_bar(window, cx))
            .children(notice.map(below_title_bar))
            .children(
                self.overlay
                    .as_ref()
                    .map(|o| self.overlay("form-overlay", o.height(), o.view(), cx))
                    .map(below_title_bar),
            )
            .children(
                self.picker
                    .as_ref()
                    .map(|p| {
                        self.overlay(
                            "container-picker-overlay",
                            PICKER_HEIGHT,
                            p.view.clone(),
                            cx,
                        )
                    })
                    .map(below_title_bar),
            )
            .children(
                self.theme_picker
                    .as_ref()
                    .map(|p| {
                        self.overlay("theme-picker-overlay", PICKER_HEIGHT, p.view.clone(), cx)
                    })
                    .map(below_title_bar),
            )
            .children(self.menu_layer(cx).map(below_title_bar))
            .children(self.panel_menu_layer(cx).map(below_title_bar))
            .children(self.session_menu_layer(cx).map(below_title_bar))
            .children(
                self.retrust
                    .as_ref()
                    .map(|r| below_title_bar(r.prompt.clone())),
            )
    }
}

/// A layer over the window below the title bar: an overlay's or menu's
/// backdrop, or a window notice, placed in it, leaves the bar free to drag
/// and double-click. Anchored menus still place in window coordinates.
fn below_title_bar(layer: impl IntoElement) -> gpui::Div {
    div()
        .absolute()
        .top(px(TITLE_BAR_HEIGHT))
        .left_0()
        .right_0()
        .bottom_0()
        .child(layer)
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
