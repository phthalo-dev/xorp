//! The sidebar: the servers' resource tree ([`crate::tree`]) as a list.
//!
//! It observes [`Servers`] and, while shown, rebuilds its rows on every
//! change, notifying only when the rows or the selection changed; hidden, it
//! skips that and rebuilds when shown again. (A notify still re-renders the
//! workspace, as GPUI marks a view's ancestors dirty; the workspace embeds
//! the sidebar cached, so its own re-renders, like terminal output, don't
//! re-render the sidebar.)
//!
//! The selection is kept by [`RowKey`] through refreshes
//! ([`keep_selection`]). The row the user chose is kept apart from the one
//! shown: while a filter hides it a nearby row is shown selected, and
//! clearing the filter brings the user's row back if it still exists. Every
//! change of the row shown selected (a click, an arrow, the filter or a
//! refresh moving it) emits [`SidebarEvent::Selected`]: the workspace shows
//! that row's overview in the centre, and focus stays here.
//! [`Sidebar::select_key`] selects a row for the workspace (a who list's
//! guest, a restored selection), opening its ancestors, without the event.
//!
//! Keys act only while it has focus (the `Sidebar` context): ↑ ↓ move, ← →
//! collapse and expand (or walk to the parent and first child), Enter opens
//! and closes a server or storage branch and emits
//! [`SidebarEvent::Primary`] on a node or guest row (a storage pool has
//! none), ⌘↩ emits [`SidebarEvent::Menu`], ⌘I [`SidebarEvent::Details`]
//! (the workspace focuses the row's overview). Other typing filters the
//! tree, shown in a small field at the top; Esc clears the filter first,
//! then emits [`SidebarEvent::Escape`] (the workspace focuses the centre).
//!
//! Mouse: a click selects (and focuses the sidebar), a double click is
//! Enter, the disclosure triangle opens and closes, and a right click
//! selects and emits `Menu` at the pointer.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::SystemTime;

use gpui::{
    AnyElement, App, AppContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Point, Render, ScrollStrategy, SharedString, StatefulInteractiveElement,
    Styled, Subscription, UniformListScrollHandle, Window, div, point, prelude::FluentBuilder, px,
    uniform_list,
};

use crate::icons::{Icon, icon};
use crate::keymap::{
    OpenActionMenu, SIDEBAR_CONTEXT, SidebarBackspace, SidebarCollapse, SidebarDetails,
    SidebarDown, SidebarEnter, SidebarEscape, SidebarExpand, SidebarUp,
};
use crate::servers::{ServerState, Servers};
use crate::theme::ActiveThemeExt;
use crate::theme::resolve::ThemeColors;
use crate::tree::{
    Row, RowKey, RowKind, RowStatus, TreeAction, TreeServer, find_row, flatten, keep_selection,
    on_enter, on_left, on_right, seed_expanded, toggle,
};

pub const ROW_HEIGHT: f32 = 24.;
/// By a guest's row while it has an SSH session open.
const INDENT: f32 = 14.;
/// Space before the first level's chevron.
const ROW_PAD: f32 = 6.;
/// The chevron's column; nesting lines run down its middle.
const CHEVRON_SLOT: f32 = 12.;
/// The status dot on a row's icon, inside its ring.
const STATUS_DOT: f32 = 6.;
const FILTER_HEIGHT: f32 = 34.;

#[derive(Debug, Clone, PartialEq)]
pub enum SidebarEvent {
    /// The row shown selected changed (a click, an arrow, the filter): the
    /// centre shows its overview.
    Selected(RowKey),
    /// Enter or a double click on a node or guest row: its primary action
    /// (a node's shell, a guest's SSH).
    Primary(RowKey),
    /// ⌘↩ or a right click: the row's action menu, anchored at the point
    /// (window coordinates).
    Menu(RowKey, Point<Pixels>),
    /// ⌘I: select the row and focus its overview.
    Details(RowKey),
    /// Esc with an empty filter: give focus back.
    Escape,
}

pub struct Sidebar {
    servers: Entity<Servers>,
    focus_handle: FocusHandle,
    width: Pixels,
    rows: Vec<Row>,
    expanded: HashSet<RowKey>,
    /// Keys whose default expansion was applied already.
    seen: HashSet<RowKey>,
    filter: String,
    /// The row shown selected.
    selected: Option<RowKey>,
    /// The row the user selected; `selected` differs while a filter hides
    /// it.
    chosen: Option<RowKey>,
    /// Drawn: rows are rebuilt only while shown.
    shown: bool,
    scroll: UniformListScrollHandle,
    /// Guests with an SSH session open, by server: their rows' glyph.
    sessions: HashMap<String, HashSet<u32>>,
    _observe: Subscription,
}

/// No sessions, for a server with none.
static NO_SESSIONS: std::sync::LazyLock<HashSet<u32>> = std::sync::LazyLock::new(HashSet::new);

impl EventEmitter<SidebarEvent> for Sidebar {}

/// The tree's view of a server, `sessions` its guests with an SSH session.
pub fn tree_server<'a>(state: &'a ServerState, sessions: &'a HashSet<u32>) -> TreeServer<'a> {
    TreeServer {
        id: &state.config.id,
        label: &state.config.label,
        resources: &state.resources,
        connecting: state.connecting,
        stale: state.stale,
        cert_problem: state.cert_problem.is_some(),
        error: state.error().map(|e| e.message()),
        last_update: state.last_ok.map(local_hh_mm),
        pending: &state.pending,
        sessions,
    }
}

/// Row `key` of `servers`' whole tree, collapsed rows aside: its label
/// and its ancestors' keys (see [`find_row`]).
pub fn find_row_in(servers: &Servers, key: &RowKey) -> Option<(String, Vec<RowKey>)> {
    let trees: Vec<TreeServer<'_>> = servers
        .iter()
        .filter(|s| s.config.id == key.server())
        .map(|s| tree_server(s, &NO_SESSIONS))
        .collect();
    find_row(&trees, key)
}

/// `hh:mm` in local time.
#[cfg(unix)]
pub(crate) fn local_hh_mm(at: SystemTime) -> String {
    let secs = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let t = secs as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`, which we own; a zeroed
    // `tm` is a valid value of that plain C struct.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if ok {
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
    } else {
        format!("{:02}:{:02}", secs / 3600 % 24, secs / 60 % 60)
    }
}

/// `hh:mm` in UTC, where there is no `localtime_r`.
#[cfg(not(unix))]
pub(crate) fn local_hh_mm(at: SystemTime) -> String {
    let secs = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{:02}:{:02}", secs / 3600 % 24, secs / 60 % 60)
}

impl Sidebar {
    pub fn new(servers: Entity<Servers>, width: Pixels, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&servers, |sidebar, _, cx| {
            if sidebar.shown {
                sidebar.refresh(cx);
            }
        });
        let mut sidebar = Sidebar {
            servers,
            focus_handle: cx.focus_handle(),
            width,
            rows: Vec::new(),
            expanded: HashSet::new(),
            seen: HashSet::new(),
            filter: String::new(),
            selected: None,
            chosen: None,
            shown: true,
            scroll: UniformListScrollHandle::new(),
            sessions: HashMap::new(),
            _observe: observe,
        };
        sidebar.refresh(cx);
        sidebar
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected(&self) -> Option<&RowKey> {
        self.selected.as_ref()
    }

    /// The row the user chose: [`Self::selected`] unless a filter hides it.
    pub fn chosen(&self) -> Option<&RowKey> {
        self.chosen.as_ref()
    }

    pub fn width(&self) -> Pixels {
        self.width
    }

    /// Its side dock's width (the workspace clamps it): tooltips are
    /// sized by it. It draws at whatever size its dock gives it.
    pub fn set_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        if width != self.width {
            self.width = width;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Whether the workspace draws it. Hidden, polls don't rebuild the
    /// rows; showing it again does, at once.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        if shown {
            self.refresh(cx);
        }
    }

    /// The guests with an SSH session open, by server: their rows show a
    /// terminal glyph. Rebuilds the rows only if it changed.
    pub fn set_sessions(
        &mut self,
        sessions: HashMap<String, HashSet<u32>>,
        cx: &mut Context<Self>,
    ) {
        if sessions != self.sessions {
            self.sessions = sessions;
            if self.shown {
                self.refresh(cx);
            }
        }
    }

    /// Rebuilds the rows from the servers, keeping the selection by key;
    /// tells a change of the row shown selected.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let old = self.selected.clone();
        self.rebuild(cx);
        self.tell_selected(old, cx);
    }

    /// Emits `Selected` if the row shown selected is no longer `old`.
    fn tell_selected(&self, old: Option<RowKey>, cx: &mut Context<Self>) {
        if let Some(key) = &self.selected
            && self.selected != old
        {
            cx.emit(SidebarEvent::Selected(key.clone()));
        }
    }

    /// Selects row `key`, opening its ancestors (and clearing a filter that
    /// hides it), without emitting `Selected`: the workspace shows it
    /// itself. Whether the row exists; if not, nothing changes.
    pub fn select_key(&mut self, key: &RowKey, cx: &mut Context<Self>) -> bool {
        let Some((_, ancestors)) = find_row_in(self.servers.read(cx), key) else {
            return false;
        };
        for ancestor in ancestors {
            self.seen.insert(ancestor.clone());
            self.expanded.insert(ancestor);
        }
        self.selected = Some(key.clone());
        self.chosen = self.selected.clone();
        self.rebuild(cx);
        if self.selected.as_ref() != Some(key) {
            // A filter hides it.
            self.filter.clear();
            self.selected = Some(key.clone());
            self.rebuild(cx);
        }
        if let Some(i) = self.selected_index() {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        cx.notify();
        true
    }

    /// Rebuilds the rows from the servers, keeping the selection by key.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let servers = self.servers.read(cx);
        let trees: Vec<TreeServer<'_>> = servers
            .iter()
            .map(|s| {
                let sessions = self.sessions.get(&s.config.id).unwrap_or(&NO_SESSIONS);
                tree_server(s, sessions)
            })
            .collect();
        seed_expanded(&trees, &mut self.expanded, &mut self.seen);
        let rows = flatten(&trees, &self.expanded, &self.filter);
        let old_selected = self.selected.clone();
        let chosen = self
            .chosen
            .as_ref()
            .and_then(|key| rows.iter().position(|r| r.key == *key));
        if let Some(i) = chosen {
            self.selected = Some(rows[i].key.clone());
        } else if let Some(i) = keep_selection(self.selected.as_ref(), self.selected_index(), &rows)
        {
            // With nothing shown (a filter matching nothing) the selection
            // waits for the rows to come back.
            self.selected = Some(rows[i].key.clone());
            if self.filter.is_empty() {
                // The user's row is gone, not just filtered out.
                self.chosen = self.selected.clone();
            }
        }
        if rows != self.rows || self.selected != old_selected {
            self.rows = rows;
            cx.notify();
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let key = self.selected.as_ref()?;
        self.rows.iter().position(|r| r.key == *key)
    }

    fn select(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(i) {
            let old = self.selected.replace(row.key.clone());
            self.chosen = self.selected.clone();
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
            self.tell_selected(old, cx);
            cx.notify();
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let i = match (self.selected_index(), down) {
            (None, _) => 0,
            (Some(i), true) => (i + 1).min(last),
            (Some(i), false) => i.saturating_sub(1),
        };
        self.select(i, cx);
    }

    fn apply(&mut self, action: TreeAction, cx: &mut Context<Self>) {
        match action {
            TreeAction::Select(i) => self.select(i, cx),
            TreeAction::Toggle(key) => {
                toggle(&mut self.expanded, &key);
                self.refresh(cx);
                cx.notify();
            }
            TreeAction::Primary(key) => cx.emit(SidebarEvent::Primary(key)),
            TreeAction::Nothing => {}
        }
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.selected_index() {
            let action = on_enter(&self.rows[i]);
            self.apply(action, cx);
        }
    }

    fn collapse(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.selected_index() {
            let action = on_left(&self.rows, i);
            self.apply(action, cx);
        }
    }

    fn expand(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.selected_index() {
            let action = on_right(&self.rows, i);
            self.apply(action, cx);
        }
    }

    /// ⌘↩ (and the primary action of a row whose action is its menu): the
    /// menu, anchored below the selected row's right end.
    pub fn open_menu(&mut self, cx: &mut Context<Self>) {
        let Some(i) = self.selected_index() else {
            return;
        };
        let state = self.scroll.0.borrow();
        let list = state.base_handle.bounds();
        let offset = state.base_handle.offset();
        let anchor = point(
            list.origin.x + list.size.width - px(12.),
            list.origin.y + offset.y + px(ROW_HEIGHT) * (i + 1) as f32,
        );
        drop(state);
        cx.emit(SidebarEvent::Menu(self.rows[i].key.clone(), anchor));
    }

    /// ⌘I on the selected row.
    fn details(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.selected_index() {
            cx.emit(SidebarEvent::Details(self.rows[i].key.clone()));
        }
    }

    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.filter.is_empty() {
            cx.emit(SidebarEvent::Escape);
        } else {
            self.set_filter(String::new(), cx);
        }
    }

    pub fn set_filter(&mut self, filter: String, cx: &mut Context<Self>) {
        if filter == self.filter {
            return;
        }
        self.filter = filter;
        self.refresh(cx);
        if let Some(i) = self.selected_index() {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn backspace(&mut self, cx: &mut Context<Self>) {
        let mut filter = self.filter.clone();
        filter.pop();
        self.set_filter(filter, cx);
    }

    /// Plain typing goes to the filter. Bound keys never get here.
    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &event.keystroke.modifiers;
        if m.platform || m.control || m.function {
            return;
        }
        let Some(text) = &event.keystroke.key_char else {
            return;
        };
        if text.chars().any(char::is_control) || (self.filter.is_empty() && text.trim().is_empty())
        {
            return;
        }
        let filter = format!("{}{text}", self.filter);
        self.set_filter(filter, cx);
        cx.stop_propagation();
    }

    fn row_mouse_down(
        &mut self,
        i: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus(window, cx);
        self.select(i, cx);
        if event.button == MouseButton::Right
            && let Some(row) = self.rows.get(i)
        {
            cx.emit(SidebarEvent::Menu(row.key.clone(), event.position));
        }
    }

    fn row_click(&mut self, i: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        if event.click_count() == 2 && self.selected_index() == Some(i) {
            self.enter(cx);
        }
    }

    fn disclosure_down(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        if let Some(row) = self.rows.get(i).filter(|r| r.expandable) {
            let key = row.key.clone();
            self.select(i, cx);
            self.apply(TreeAction::Toggle(key), cx);
        }
    }

    fn status_color(&self, status: RowStatus, cx: &App) -> Option<Hsla> {
        let c = &cx.theme().colors;
        Some(match status {
            RowStatus::Online | RowStatus::Running => c.status_online,
            RowStatus::Offline => c.error.color,
            RowStatus::Stopped => c.status_offline,
            RowStatus::Paused => c.warning.color,
            RowStatus::Other => c.status_other,
            RowStatus::Pending => c.info.color,
            RowStatus::None => return None,
        })
    }

    /// The server row's full error, as its tooltip.
    fn server_error(&self, key: &RowKey, cx: &App) -> Option<String> {
        let RowKey::Server(id) = key else {
            return None;
        };
        self.servers
            .read(cx)
            .state(id)
            .and_then(|s| s.error())
            .map(|e| e.message())
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let focused = self.focus_handle.contains_focused(window, cx);
        let selected = self.selected_index();
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        range
            .filter_map(|i| {
                let row = self.rows.get(i)?;
                let is_selected = selected == Some(i);
                let mut fg = c.text;
                let mut detail_fg = muted;
                if row.dimmed {
                    fg = c.text_disabled;
                    // Dimmer than the label; no role below text_disabled.
                    detail_fg = detail_fg.opacity(0.6);
                }
                let row_bg = row_background(c, is_selected, focused);
                let group = SharedString::from(format!("sidebar-row-{i}"));
                let chevron = div()
                    .id(("disclosure", i))
                    .debug_selector(move || format!("sidebar-chevron-{i}"))
                    .flex_none()
                    .w(px(CHEVRON_SLOT))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(row.expandable, |d| {
                        let glyph = if row.expanded {
                            Icon::ChevronDown
                        } else {
                            Icon::ChevronRight
                        };
                        d.child(icon(glyph, c.icon_muted).size(px(10.)))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, _, window, cx| {
                                    cx.stop_propagation();
                                    s.disclosure_down(i, window, cx)
                                }),
                            )
                    });
                let icon_fg = if row.dimmed { c.text_disabled } else { c.icon };
                let dot = self.status_color(row.status, cx).map(|color| {
                    div()
                        .debug_selector(move || format!("sidebar-status-{i}"))
                        .absolute()
                        .right(px(-2.))
                        .bottom(px(-2.))
                        .size(px(STATUS_DOT + 3.))
                        .rounded_full()
                        .border(px(1.5))
                        .border_color(row_bg.rest)
                        .bg(dot_fill(color, row_bg.rest, row.dimmed))
                        .group_hover(group.clone(), |s| {
                            s.border_color(row_bg.hover).bg(dot_fill(
                                color,
                                row_bg.hover,
                                row.dimmed,
                            ))
                        })
                });
                let kind_icon = div()
                    .debug_selector(move || format!("sidebar-icon-{i}"))
                    .relative()
                    .flex_none()
                    .size(px(14.))
                    .ml(px(4.))
                    .child(icon(row_icon(row.kind, row.expanded), icon_fg))
                    .children(dot);
                // One line per level above the row, under that level's
                // chevron.
                let guides = (0..row.depth).map(|level| {
                    div()
                        .debug_selector(move || format!("sidebar-guide-{i}-{level}"))
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(
                            ROW_PAD + INDENT * f32::from(level) + CHEVRON_SLOT / 2. - 0.5
                        ))
                        .w(px(1.))
                        .bg(c.panel_indent_guide)
                });
                let tooltip = self.server_error(&row.key, cx);
                let item = div()
                    .id(("sidebar-row", i))
                    .debug_selector(|| format!("sidebar-row-{i}"))
                    .group(group.clone())
                    .relative()
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .flex()
                    .items_center()
                    .pl(px(ROW_PAD + INDENT * f32::from(row.depth)))
                    .pr(px(8.))
                    .text_size(px(13.))
                    .text_color(fg)
                    .when(is_selected, |d| {
                        d.bg(if focused {
                            c.element_selected
                        } else {
                            c.element_background
                        })
                    })
                    .when(!is_selected, |d| d.hover(|s| s.bg(c.ghost_element_hover)))
                    .children(guides)
                    .child(chevron)
                    .child(kind_icon)
                    .child(
                        div()
                            .flex_none()
                            .ml(px(6.))
                            .max_w(self.width * 0.6)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(row.depth == 0, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(row.label.clone()),
                    )
                    .when(row.session, |d| {
                        d.child(
                            div()
                                .debug_selector(move || format!("sidebar-session-{i}"))
                                .flex_none()
                                .ml(px(6.))
                                .child(icon(Icon::Terminal, detail_fg).size(px(12.))),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .ml(px(6.))
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_right()
                            .text_size(px(11.))
                            .text_color(detail_fg)
                            .child(row.detail.clone()),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |s, e, window, cx| s.row_mouse_down(i, e, window, cx)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |s, e, window, cx| s.row_mouse_down(i, e, window, cx)),
                    )
                    .on_click(cx.listener(move |s, e, _, cx| s.row_click(i, e, cx)))
                    .when_some(tooltip, |d, text| {
                        let text = SharedString::from(text);
                        d.tooltip(move |_, cx| {
                            let text = text.clone();
                            cx.new(|_| Tooltip(text)).into()
                        })
                    });
                Some(item.into_any_element())
            })
            .collect()
    }
}

/// A row's background at rest and under the pointer, flattened onto the
/// panel so the status dot's ring can match it exactly (a translucent ring
/// would tint with the dot's own colour).
pub(crate) struct RowBackground {
    pub rest: Hsla,
    pub hover: Hsla,
}

pub(crate) fn row_background(c: &ThemeColors, selected: bool, focused: bool) -> RowBackground {
    let panel = c.panel_background;
    let rest = match (selected, focused) {
        (true, true) => panel.blend(c.element_selected),
        (true, false) => panel.blend(c.element_background),
        (false, _) => panel,
    };
    // A selected row keeps its colour under the pointer.
    let hover = if selected {
        rest
    } else {
        panel.blend(c.ghost_element_hover)
    };
    RowBackground { rest, hover }
}

/// The status dot's colour; a dimmed row's is faded onto the row, opaque,
/// so the icon beneath doesn't show through.
pub(crate) fn dot_fill(status: Hsla, row: Hsla, dimmed: bool) -> Hsla {
    if dimmed {
        row.blend(status.opacity(0.5))
    } else {
        row.blend(status)
    }
}

/// The icon for a row of `kind`; the storage group's folder opens with it.
pub(crate) fn row_icon(kind: RowKind, expanded: bool) -> Icon {
    match kind {
        RowKind::Server => Icon::Network,
        RowKind::Node => Icon::Server,
        RowKind::Vm => Icon::Monitor,
        RowKind::Container => Icon::Box,
        RowKind::StorageGroup if expanded => Icon::FolderOpen,
        RowKind::StorageGroup => Icon::Folder,
        RowKind::Storage => Icon::Database,
    }
}

/// A plain text tooltip.
pub(crate) struct Tooltip(pub(crate) SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = &cx.theme().colors;
        div()
            .max_w(px(360.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(c.elevated_surface_background)
            .border_1()
            // Every border role is the elevated surface's own colour in Xorp
            // Dark, so none would show here.
            .border_color(c.text_muted.opacity(0.5))
            .text_color(c.text)
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let filter = (!self.filter.is_empty()).then(|| {
            div()
                .flex_none()
                .h(px(FILTER_HEIGHT))
                .px(px(8.))
                .flex()
                .items_center()
                .child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(c.border)
                        .bg(c.surface_background)
                        .text_size(px(12.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(format!("{}▏", self.filter)),
                )
        });
        let body = if self.rows.is_empty() && !self.filter.is_empty() {
            div()
                .flex_1()
                .px(px(14.))
                .py(px(8.))
                .text_size(px(12.))
                .text_color(c.text_muted)
                .child("No matches")
                .into_any_element()
        } else {
            uniform_list(
                "sidebar-rows",
                self.rows.len(),
                cx.processor(Self::render_rows),
            )
            .track_scroll(&self.scroll)
            .flex_1()
            .into_any_element()
        };
        div()
            .id("sidebar")
            .key_context(SIDEBAR_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|s, _: &SidebarUp, _, cx| s.step(false, cx)))
            .on_action(cx.listener(|s, _: &SidebarDown, _, cx| s.step(true, cx)))
            .on_action(cx.listener(|s, _: &SidebarCollapse, _, cx| s.collapse(cx)))
            .on_action(cx.listener(|s, _: &SidebarExpand, _, cx| s.expand(cx)))
            .on_action(cx.listener(|s, _: &SidebarEnter, _, cx| s.enter(cx)))
            .on_action(cx.listener(|s, _: &SidebarEscape, _, cx| s.escape(cx)))
            .on_action(cx.listener(|s, _: &SidebarBackspace, _, cx| s.backspace(cx)))
            .on_action(cx.listener(|s, _: &OpenActionMenu, _, cx| s.open_menu(cx)))
            .on_action(cx.listener(|s, _: &SidebarDetails, _, cx| s.details(cx)))
            .on_key_down(cx.listener(|s, e, _, cx| s.key_down(e, cx)))
            .size_full()
            .flex()
            .flex_col()
            .pt(px(4.))
            .bg(c.panel_background)
            .text_color(c.text)
            .children(filter)
            .child(body)
    }
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn each_kind_has_its_icon() {
        assert_eq!(row_icon(RowKind::Server, true), Icon::Network);
        assert_eq!(row_icon(RowKind::Node, true), Icon::Server);
        assert_eq!(row_icon(RowKind::Vm, false), Icon::Monitor);
        assert_eq!(row_icon(RowKind::Container, false), Icon::Box);
        assert_eq!(row_icon(RowKind::Storage, false), Icon::Database);
        assert_eq!(row_icon(RowKind::StorageGroup, false), Icon::Folder);
        assert_eq!(row_icon(RowKind::StorageGroup, true), Icon::FolderOpen);
    }

    /// The dot's ring and fill are opaque in every row state of both
    /// bundled themes, so neither the dot's colour nor the icon shows
    /// through the ring or a faded dot.
    #[test]
    fn status_dot_colours_are_opaque() {
        use crate::theme::resolve::{xorp_dark, xorp_light};
        for theme in [xorp_dark(), xorp_light()] {
            let c = &theme.colors;
            for (selected, focused) in [(false, false), (true, false), (true, true)] {
                let bg = row_background(c, selected, focused);
                assert_eq!(bg.rest.a, 1.0, "{selected} {focused}");
                assert_eq!(bg.hover.a, 1.0, "{selected} {focused}");
                for dimmed in [false, true] {
                    assert_eq!(dot_fill(c.status_online, bg.rest, dimmed).a, 1.0);
                }
            }
            let selected = row_background(c, true, true);
            assert_eq!(selected.rest, c.panel_background.blend(c.element_selected));
            let plain = row_background(c, false, false);
            assert_eq!(plain.hover, c.panel_background.blend(c.ghost_element_hover));
        }
    }
}

#[cfg(test)]
mod view_tests {
    use std::sync::Arc;

    use gpui::TestAppContext;
    use proxmox_api::{MemorySecrets, Secret, SecretStore};

    use super::*;
    use crate::settings::ServerConfig;

    /// A server whose host refuses connections: the row appears at once
    /// and goes offline, never empty.
    #[test]
    fn added_server_shows_its_row() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut cx = TestAppContext::single();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        let sidebar = cx.new(|cx| Sidebar::new(servers.clone(), px(260.), cx));
        assert!(sidebar.read_with(&cx, |s, _| s.rows().is_empty()));

        let config = ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "127.0.0.1".into(),
            port,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: Default::default(),
            guests: Default::default(),
        };
        servers.update(&mut cx, |s, cx| s.add(config, Secret::new("s3cret"), cx));
        let rows = sidebar.read_with(&cx, |s, _| s.rows().to_vec());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, RowKey::Server("s1".into()));
        assert_eq!(rows[0].label, "Lab");
        assert_eq!(rows[0].detail, "Connecting…");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let row = sidebar.read_with(&cx, |s, _| s.rows()[0].clone());
            if row.status == RowStatus::Offline {
                assert!(
                    row.detail.starts_with("Couldn't reach 127.0.0.1"),
                    "{row:?}"
                );
                assert!(!row.detail.contains("s3cret"));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never went offline");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Typing filters, Esc clears the filter first and then hands focus
    /// back; ⌘↩ asks for the menu of the selected row.
    #[test]
    fn keys_filter_escape_and_menu() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut cx = TestAppContext::single();
        cx.update(crate::keymap::bind_keys);
        // No secret stored: it never connects anywhere.
        let mut settings = crate::settings::Settings::default();
        settings.upsert_server(ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: Default::default(),
            guests: Default::default(),
        });
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        let window = cx.add_window(|_, cx| Sidebar::new(servers.clone(), px(260.), cx));
        let view = window.root(&mut cx).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &SidebarEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        cx.run_until_parked();
        window
            .update(&mut cx, |s, window, cx| s.focus(window, cx))
            .unwrap();

        cx.simulate_keystrokes(window.into(), "down");
        assert_eq!(
            view.read_with(&cx, |s, _| s.selected().cloned()),
            Some(RowKey::Server("s1".into()))
        );
        assert_eq!(
            events.borrow_mut().drain(..).collect::<Vec<_>>(),
            vec![SidebarEvent::Selected(RowKey::Server("s1".into()))]
        );

        cx.simulate_keystrokes(window.into(), "z q");
        view.read_with(&cx, |s, _| {
            assert_eq!(s.filter, "zq");
            assert!(s.rows().is_empty());
        });
        cx.simulate_keystrokes(window.into(), "backspace");
        assert_eq!(view.read_with(&cx, |s, _| s.filter.clone()), "z");
        cx.simulate_keystrokes(window.into(), "escape");
        view.read_with(&cx, |s, _| {
            assert!(s.filter.is_empty());
            assert_eq!(s.rows().len(), 1);
            assert_eq!(s.selected(), Some(&RowKey::Server("s1".into())));
        });
        assert!(events.borrow().is_empty(), "the first Esc only cleared");

        cx.simulate_keystrokes(window.into(), "cmd-enter escape");
        let events = events.borrow();
        assert!(matches!(
            events.as_slice(),
            [SidebarEvent::Menu(RowKey::Server(id), _), SidebarEvent::Escape] if id == "s1"
        ));
    }

    fn lab_sidebar(cx: &mut TestAppContext) -> (Entity<Servers>, Entity<Sidebar>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = crate::settings::Settings::default();
        settings.upsert_server(ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: Default::default(),
            guests: Default::default(),
        });
        settings.save(&path).unwrap();
        // No secret stored: it never connects anywhere.
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        servers.update(cx, |s, cx| s.set_resources_for_test("s1", lab(), cx));
        let sidebar = cx.new(|cx| Sidebar::new(servers.clone(), px(260.), cx));
        (servers, sidebar)
    }

    fn lab() -> Vec<proxmox_api::Resource> {
        use proxmox_api::{GuestKind, Resource};
        let guest = |vmid, name: &str| Resource::Guest {
            kind: GuestKind::Lxc,
            vmid,
            node: "pve1".into(),
            name: Some(name.into()),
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
        };
        vec![guest(100, "web"), guest(102, "db"), guest(104, "mail")]
    }

    fn guest(vmid: u32) -> RowKey {
        RowKey::Guest {
            server: "s1".into(),
            vmid,
        }
    }

    #[test]
    fn clearing_the_filter_restores_the_chosen_row() {
        let mut cx = TestAppContext::single();
        let (_servers, sidebar) = lab_sidebar(&mut cx);
        sidebar.update(&mut cx, |s, cx| {
            let i = s.rows().iter().position(|r| r.key == guest(102)).unwrap();
            s.select(i, cx);
            s.set_filter("web".into(), cx);
            assert_eq!(s.selected(), Some(&guest(100)), "a nearby row stands in");
            s.set_filter("we".into(), cx);
            s.set_filter(String::new(), cx);
            assert_eq!(s.selected(), Some(&guest(102)), "the user's row is back");
        });
    }

    #[test]
    fn hidden_sidebar_rebuilds_when_shown() {
        let mut cx = TestAppContext::single();
        let (servers, sidebar) = lab_sidebar(&mut cx);
        let count = |cx: &mut TestAppContext| sidebar.read_with(cx, |s, _| s.rows().len());
        assert_eq!(count(&mut cx), 5);
        sidebar.update(&mut cx, |s, cx| s.set_shown(false, cx));
        let mut fewer = lab();
        fewer.pop();
        servers.update(&mut cx, |s, cx| s.set_resources_for_test("s1", fewer, cx));
        cx.run_until_parked();
        assert_eq!(count(&mut cx), 5, "hidden: not rebuilt");
        sidebar.update(&mut cx, |s, cx| s.set_shown(true, cx));
        assert_eq!(count(&mut cx), 4);
    }

    fn events(
        sidebar: &Entity<Sidebar>,
        cx: &mut TestAppContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<SidebarEvent>>> {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(sidebar, move |_, e: &SidebarEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        events
    }

    /// Every change of the selection the user sees is told: a click or an
    /// arrow, and the filter moving the shown row; choosing the same row
    /// again isn't.
    #[test]
    fn selection_changes_emit_selected() {
        let mut cx = TestAppContext::single();
        let (_servers, sidebar) = lab_sidebar(&mut cx);
        let events = events(&sidebar, &mut cx);
        let take = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            std::mem::take(&mut *events.borrow_mut())
        };
        sidebar.update(&mut cx, |s, cx| {
            let i = s.rows().iter().position(|r| r.key == guest(102)).unwrap();
            s.select(i, cx);
        });
        assert_eq!(take(&mut cx), vec![SidebarEvent::Selected(guest(102))]);
        sidebar.update(&mut cx, |s, cx| {
            let i = s.rows().iter().position(|r| r.key == guest(102)).unwrap();
            s.select(i, cx);
        });
        assert_eq!(take(&mut cx), vec![]);
        sidebar.update(&mut cx, |s, cx| s.step(true, cx));
        assert_eq!(take(&mut cx), vec![SidebarEvent::Selected(guest(104))]);
        sidebar.update(&mut cx, |s, cx| s.set_filter("web".into(), cx));
        assert_eq!(take(&mut cx), vec![SidebarEvent::Selected(guest(100))]);
        sidebar.update(&mut cx, |s, cx| s.set_filter(String::new(), cx));
        assert_eq!(take(&mut cx), vec![SidebarEvent::Selected(guest(104))]);
    }

    /// `select_key` opens the row's ancestors and selects it quietly (the
    /// caller shows it); a row that doesn't exist changes nothing.
    #[test]
    fn select_key_expands_ancestors() {
        let mut cx = TestAppContext::single();
        let (_servers, sidebar) = lab_sidebar(&mut cx);
        let node = RowKey::Node {
            server: "s1".into(),
            node: "pve1".into(),
        };
        sidebar.update(&mut cx, |s, cx| {
            s.apply(TreeAction::Toggle(node.clone()), cx);
            assert!(!s.rows().iter().any(|r| r.key == guest(102)), "collapsed");
        });
        let events = events(&sidebar, &mut cx);
        sidebar.update(&mut cx, |s, cx| {
            assert!(s.select_key(&guest(102), cx));
            assert_eq!(s.selected(), Some(&guest(102)));
            assert!(s.rows().iter().any(|r| r.key == guest(102)), "expanded");
            assert!(!s.select_key(&guest(999), cx));
            assert_eq!(s.selected(), Some(&guest(102)));
        });
        cx.run_until_parked();
        assert!(events.borrow().is_empty());
    }

    /// Enter on a guest or node row is its primary action; on a server it
    /// opens and closes the server, telling nothing.
    #[test]
    fn enter_is_primary_on_guests_only_toggles_servers() {
        let mut cx = TestAppContext::single();
        let (_servers, sidebar) = lab_sidebar(&mut cx);
        sidebar.update(&mut cx, |s, cx| {
            s.select_key(&guest(102), cx);
        });
        let events = events(&sidebar, &mut cx);
        sidebar.update(&mut cx, |s, cx| s.enter(cx));
        cx.run_until_parked();
        assert_eq!(
            events.borrow_mut().drain(..).collect::<Vec<_>>(),
            vec![SidebarEvent::Primary(guest(102))]
        );
        sidebar.update(&mut cx, |s, cx| {
            s.select_key(&RowKey::Server("s1".into()), cx);
            s.enter(cx);
            assert_eq!(s.rows().len(), 1, "closed");
        });
        cx.run_until_parked();
        assert!(events.borrow().is_empty());
    }
}
