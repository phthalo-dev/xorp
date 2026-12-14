//! The docks around the centre: each dock's header (its panels' tabs and
//! the ⋯ button), its shown panel's body, the resize handles on the docks'
//! inner edges and the panel menu (Dock left / Dock right / Dock bottom).
//!
//! The model is [`DockLayout`]; every change to it goes through
//! [`Workspace::update_layout`], which saves it, and a resize saves only
//! when the pointer is released.
//!
//! Resources and Tasks are drawn only while a server is configured;
//! Terminal also while a node is open (SSH-only use). A dock whose active
//! panel isn't drawn shows its first drawn one. The Terminal panel's body is
//! the workspace's own rendering ([`Workspace::terminal_panel`]), not an
//! embedded view.

use gpui::{
    Anchor, AnyElement, App, AppContext, Context, CursorStyle, DispatchPhase, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Render,
    StatefulInteractiveElement, StyleRefinement, Styled, Subscription, Window, canvas, div, point,
    prelude::FluentBuilder, px,
};

use super::title_bar::STATUS_BAR_HEIGHT;
use super::{Workspace, Zone};
use crate::dock::{DockLayout, DockSide, PanelId};
use crate::keymap::{DockBottom, DockLeft, DockRight, MenuClose, PANEL_MENU_CONTEXT};
use crate::settings;
use crate::theme::ActiveThemeExt;

/// A dock header's height.
const HEADER_HEIGHT: f32 = 26.;
/// A resize handle's thickness, straddling the dock's inner edge.
const HANDLE: f32 = 6.;
const MENU_WIDTH: f32 = 160.;

/// A dock resize in progress: the size follows the pointer's travel since
/// the press.
#[derive(Clone, Copy, Debug)]
pub(super) struct DockDrag {
    side: DockSide,
    start: Point<Pixels>,
    start_size: f32,
    /// The dock's stored size at the press (`None`: the default).
    saved_size: Option<f32>,
}

/// The size of the dock on `side` after dragging its inner edge by `delta`
/// logical pixels from `start_size`: away from the centre grows it. Not
/// clamped (the layout clamps); no or NaN travel keeps `start_size`.
pub(super) fn dragged_size(side: DockSide, start_size: f32, delta: Point<f32>) -> f32 {
    let size = match side {
        DockSide::Left => start_size + delta.x,
        DockSide::Right => start_size - delta.x,
        DockSide::Bottom => start_size - delta.y,
    };
    // No travel along its axis: the size stands, a fractional default
    // (40% of the frame) unrounded, so a click doesn't save it.
    if size.is_nan() || size == start_size {
        start_size
    } else {
        size.round()
    }
}

fn side_label(side: DockSide) -> &'static str {
    match side {
        DockSide::Left => "Dock left",
        DockSide::Right => "Dock right",
        DockSide::Bottom => "Dock bottom",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelMenuEvent {
    Move(DockSide),
    Close,
}

/// A panel's menu: move it to another dock. The dock it is in is shown
/// disabled.
pub struct PanelMenu {
    current: DockSide,
    focus_handle: FocusHandle,
}

impl EventEmitter<PanelMenuEvent> for PanelMenu {}

impl PanelMenu {
    pub fn new(current: DockSide, cx: &mut Context<Self>) -> Self {
        PanelMenu {
            current,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Each dock, enabled unless it is the panel's.
    pub fn items(&self) -> Vec<(DockSide, bool)> {
        DockSide::ALL
            .into_iter()
            .map(|s| (s, s != self.current))
            .collect()
    }

    fn choose(&mut self, side: DockSide, cx: &mut Context<Self>) {
        if side != self.current {
            cx.emit(PanelMenuEvent::Move(side));
        }
    }
}

impl Focusable for PanelMenu {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PanelMenu {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        let rows = self.items().into_iter().map(|(side, enabled)| {
            div()
                .id(("panel-menu-item", side as usize))
                .h(px(24.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .text_color(if enabled { c.text } else { muted })
                .when(enabled, |d| {
                    d.cursor_pointer().hover(|s| s.bg(c.ghost_element_hover))
                })
                .child(side_label(side))
                .on_click(cx.listener(move |menu, _, _, cx| menu.choose(side, cx)))
        });
        div()
            .id("panel-menu")
            .debug_selector(|| "panel-menu".into())
            .key_context(PANEL_MENU_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|m, _: &DockLeft, _, cx| m.choose(DockSide::Left, cx)))
            .on_action(cx.listener(|m, _: &DockRight, _, cx| m.choose(DockSide::Right, cx)))
            .on_action(cx.listener(|m, _: &DockBottom, _, cx| m.choose(DockSide::Bottom, cx)))
            .on_action(cx.listener(|_, _: &MenuClose, _, cx| cx.emit(PanelMenuEvent::Close)))
            // A press inside never reaches the backdrop behind.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .w(px(MENU_WIDTH))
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

/// The open panel menu, for `panel`, anchored at `anchor` (window
/// coordinates); focus goes back to `return_focus` when it closes.
pub(super) struct PanelMenuState {
    pub(super) view: Entity<PanelMenu>,
    pub(super) panel: PanelId,
    anchor: Point<Pixels>,
    /// Anchored on the status bar: the menu opens upward from it.
    opens_up: bool,
    pub(super) return_focus: Option<FocusHandle>,
    _events: Subscription,
}

impl Workspace {
    // ---- the model ----

    /// Whether `panel` has anything to draw: Resources and Tasks need a
    /// server; Terminal a server or an open node.
    pub(super) fn panel_available(&self, panel: PanelId) -> bool {
        match panel {
            PanelId::Terminal => self.has_servers || !self.nodes.is_empty(),
            PanelId::Resources | PanelId::Tasks => self.has_servers,
        }
    }

    /// The panels the dock on `side` draws, in order.
    fn drawn_panels(&self, side: DockSide) -> Vec<PanelId> {
        self.layout
            .dock(side)
            .panels
            .iter()
            .copied()
            .filter(|p| self.panel_available(*p))
            .collect()
    }

    /// The panel the dock on `side` draws: its active one if drawn, else
    /// its first drawn one. None while hidden or with nothing to draw.
    pub(super) fn shown_panel(&self, side: DockSide) -> Option<PanelId> {
        if !self.layout.dock(side).visible || (side != DockSide::Bottom && self.maximized()) {
            return None;
        }
        let panels = self.drawn_panels(side);
        let active = self.layout.dock(side).active;
        active
            .filter(|a| panels.contains(a))
            .or_else(|| panels.first().copied())
    }

    /// The bottom dock fills the window: maximized, and with something to
    /// draw. The centre and the side docks are then not drawn.
    pub(super) fn maximized(&self) -> bool {
        self.layout.bottom_maximized()
            && self.layout.dock(DockSide::Bottom).visible
            && !self.drawn_panels(DockSide::Bottom).is_empty()
    }

    pub(super) fn panel_shown(&self, panel: PanelId) -> bool {
        self.shown_panel(self.layout.dock_of(panel)) == Some(panel)
    }

    /// A panel's tab label: Tasks counts the tasks Xorp started that still
    /// run.
    pub(super) fn panel_label(&self, panel: PanelId, cx: &App) -> String {
        match panel {
            PanelId::Resources => "Resources".into(),
            PanelId::Terminal => "Terminal".into(),
            PanelId::Tasks => match self.tasks_panel.read(cx).running_count() {
                0 => "Tasks".into(),
                n => format!("Tasks {n}"),
            },
        }
    }

    /// Changes the layout with `change`; if that changed anything, the
    /// sidebar learns whether it is drawn, tmux is sized once if Terminal
    /// was shown or moved, the shown overview polls only if the centre is
    /// drawn, and the layout is saved.
    pub(super) fn update_layout(
        &mut self,
        change: impl FnOnce(&mut DockLayout),
        cx: &mut Context<Self>,
    ) {
        let before = self.layout.clone();
        change(&mut self.layout);
        if self.layout != before {
            if self.layout.dock_of(PanelId::Terminal) != before.dock_of(PanelId::Terminal) {
                self.resize_pending = true;
            }
            self.sync_sidebar(cx);
            self.sync_terminal_shown(cx);
            self.sync_overview_visibility(cx);
            self.save_layout(cx);
            cx.notify();
        }
    }

    /// Writes the layout to the settings file, keeping the rest of it.
    pub(super) fn save_layout(&self, _: &App) {
        let Some(path) = &self.settings_path else {
            return;
        };
        #[cfg(test)]
        self.layout_saves.set(self.layout_saves.get() + 1);
        let mut settings = match settings::Settings::load(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("xorp: not saving the layout: {e}");
                return;
            }
        };
        settings.layout = self.layout.to_settings();
        // A saved selection still waiting for its row stays saved.
        settings.layout.selection = self
            .pending_selection
            .clone()
            .or_else(|| self.overviews.shown().cloned());
        if let Err(e) = settings.save(path) {
            eprintln!("xorp: could not save {}: {e}", path.display());
        }
    }

    /// Whether focus is inside a panel of the dock on `side`.
    fn dock_has_focus(&self, side: DockSide, window: &Window, cx: &App) -> bool {
        self.focused_panel(window, cx)
            .is_some_and(|p| self.drawn_panels(side).contains(&p))
    }

    /// ⌘B, ⌘J, ⌘⌥B: shows or hides the dock on `side` (an empty one stays
    /// hidden). Hiding it with focus inside gives focus back. Not over an
    /// overlay, and not with nothing in it to draw.
    pub(super) fn toggle_dock(
        &mut self,
        side: DockSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_stale_maximize(cx);
        if self.modal_open() || self.drawn_panels(side).is_empty() {
            return;
        }
        let had_focus = self.dock_has_focus(side, window, cx);
        self.update_layout(|l| l.toggle(side), cx);
        if had_focus && !self.layout.dock(side).visible {
            self.focus_from_dock(window, cx);
        }
    }

    /// ⌘B: the dock holding Resources.
    pub(super) fn toggle_resources_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_servers {
            return;
        }
        let side = self.layout.dock_of(PanelId::Resources);
        self.toggle_dock(side, window, cx);
    }

    /// A maximize flag with nothing drawn in the bottom dock (no server
    /// yet) is cleared, so it neither costs a side dock a press nor
    /// maximizes the window later on its own.
    fn drop_stale_maximize(&mut self, cx: &mut Context<Self>) {
        if self.layout.bottom_maximized() && !self.maximized() {
            self.update_layout(|l| l.clear_maximized(), cx);
        }
    }

    /// ⌘⇧Esc: maximizes the bottom dock (showing it first if hidden), or
    /// restores it. Not over an overlay, and not with nothing in the dock to
    /// draw. Focus in the centre or a side dock moves to the dock's panel.
    pub(super) fn toggle_maximize_bottom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_stale_maximize(cx);
        if self.modal_open() || self.drawn_panels(DockSide::Bottom).is_empty() {
            return;
        }
        let was_maximized = self.maximized();
        self.update_layout(|l| l.toggle_maximized(), cx);
        if !was_maximized && !self.dock_has_focus(DockSide::Bottom, window, cx) {
            self.focus_from_dock(window, cx);
        }
    }

    /// The focus handle `panel` takes: Terminal's active tab's target.
    fn panel_focus_handle(&self, panel: PanelId, cx: &App) -> Option<FocusHandle> {
        match panel {
            PanelId::Resources => Some(self.sidebar.focus_handle(cx)),
            PanelId::Tasks => Some(self.tasks_panel.focus_handle(cx)),
            PanelId::Terminal => self.terminal_target(cx),
        }
    }

    /// The bottom dock's shown panel's focus handle, while it fills the
    /// window: the only thing drawn.
    pub(super) fn maximized_target(&self, cx: &App) -> Option<FocusHandle> {
        if !self.maximized() {
            return None;
        }
        self.panel_focus_handle(self.shown_panel(DockSide::Bottom)?, cx)
    }

    /// Focus leaving a dock (Esc in Tasks, or its dock hidden): where the
    /// workspace's focus goes, the Terminal panel's active tab or the
    /// centre (the maximized bottom dock's panel, when that is all there
    /// is).
    pub(super) fn focus_from_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_active(true, window, cx);
    }

    /// Moves `panel` to the dock on `side`, shown and active there.
    pub(super) fn move_panel(&mut self, panel: PanelId, side: DockSide, cx: &mut Context<Self>) {
        self.update_layout(|l| l.move_panel(panel, side), cx);
    }

    /// A click on `panel`'s tab: it becomes its dock's shown panel, and
    /// takes focus (the panel it replaces is no longer drawn): Terminal's
    /// active tab for Terminal.
    pub(super) fn activate_panel(
        &mut self,
        panel: PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_layout(|l| l.activate(panel), cx);
        if panel == PanelId::Terminal {
            self.zone = Zone::Terminal;
            self.focus_active(true, window, cx);
            return;
        }
        if let Some(handle) = self.panel_focus_handle(panel, cx) {
            window.focus(&handle, cx);
        }
    }

    // ---- the panel menu ----

    /// The panel's menu at `anchor`, focused. Not over another modal.
    pub(super) fn open_panel_menu(
        &mut self,
        panel: PanelId,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() {
            return;
        }
        let current = self.layout.dock_of(panel);
        let view = cx.new(|cx| PanelMenu::new(current, cx));
        let events = cx.subscribe_in(&view, window, Self::on_panel_menu_event);
        let return_focus = window.focused(cx);
        window.focus(&view.focus_handle(cx), cx);
        // A press on the status bar: the menu opens upward from its top.
        let status_top = px(f32::from(window.viewport_size().height) - STATUS_BAR_HEIGHT);
        let opens_up = anchor.y >= status_top;
        let anchor = if opens_up {
            point(anchor.x, status_top)
        } else {
            anchor
        };
        self.panel_menu = Some(PanelMenuState {
            view,
            panel,
            anchor,
            opens_up,
            return_focus,
            _events: events,
        });
        cx.notify();
    }

    fn on_panel_menu_event(
        &mut self,
        _: &Entity<PanelMenu>,
        event: &PanelMenuEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.panel_menu.as_ref().map(|m| m.panel) else {
            return;
        };
        self.close_panel_menu(window, cx);
        if let PanelMenuEvent::Move(side) = event {
            self.move_panel(panel, *side, cx);
            // The focus given back may be in a panel the move hid (one
            // now behind the moved panel's tab).
            if let Some(focused) = self.focused_panel(window, cx)
                && !self.panel_shown(focused)
            {
                self.focus_from_dock(window, cx);
            }
        }
    }

    /// The panel focus is in, if any.
    fn focused_panel(&self, window: &Window, cx: &App) -> Option<PanelId> {
        PanelId::ALL.into_iter().find(|p| {
            let handle = match p {
                PanelId::Resources => self.sidebar.focus_handle(cx),
                PanelId::Tasks => self.tasks_panel.focus_handle(cx),
                PanelId::Terminal => self.terminal_focus.clone(),
            };
            handle.contains_focused(window, cx)
        })
    }

    /// Closes the panel menu, giving focus back to where it was.
    fn close_panel_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.panel_menu.take() else {
            return;
        };
        match menu.return_focus {
            Some(handle) => window.focus(&handle, cx),
            None => self.focus_active(true, window, cx),
        }
        cx.notify();
    }

    /// The open panel menu at its anchor, over a transparent backdrop whose
    /// press closes it.
    pub(super) fn panel_menu_layer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.panel_menu.as_ref()?;
        Some(
            div()
                .id("panel-menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|ws, _, window, cx| ws.close_panel_menu(window, cx)),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|ws, _, window, cx| ws.close_panel_menu(window, cx)),
                )
                .child(
                    gpui::anchored()
                        .position(menu.anchor)
                        .when(menu.opens_up, |a| a.anchor(Anchor::BottomLeft))
                        .snap_to_window_with_margin(px(8.))
                        .child(menu.view.clone()),
                )
                .into_any_element(),
        )
    }

    // ---- resizing ----

    /// A press on the inner edge of the dock on `side`, at `at`.
    fn start_dock_drag(
        &mut self,
        side: DockSide,
        at: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.shown_panel(side).is_none() {
            return;
        }
        let height = self.frame_height(window);
        self.dock_drag = Some(DockDrag {
            side,
            start: at,
            start_size: self.layout.size(side, height),
            saved_size: self.layout.dock(side).size,
        });
        cx.notify();
    }

    /// The pointer at `at` mid-resize (`released`: the resize is over). The
    /// size is saved only on release, and only if it differs from the size
    /// at the press.
    fn dock_drag_to(
        &mut self,
        at: Point<Pixels>,
        released: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.dock_drag else {
            return;
        };
        let height = self.frame_height(window);
        let delta = point(
            f32::from(at.x - drag.start.x),
            f32::from(at.y - drag.start.y),
        );
        let size = dragged_size(drag.side, drag.start_size, delta);
        let before = self.layout.dock(drag.side).size;
        // Still at the start: a default size stays the default.
        if size != drag.start_size || before != drag.saved_size {
            self.layout.set_size(drag.side, size, height);
        }
        if self.layout.dock(drag.side).size != before {
            self.sync_sidebar(cx);
            cx.notify();
        }
        if released {
            self.dock_drag = None;
            if self.layout.size(drag.side, height) != drag.start_size {
                self.save_layout(cx);
            }
            cx.notify();
        }
    }

    /// The resize handle on the inner edge of the dock on `side`, sized
    /// `size`: positioned in the frame's row (sides) or the centre column
    /// (bottom).
    pub(super) fn dock_handle(
        &self,
        side: DockSide,
        size: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let edge = px(size - HANDLE / 2.);
        let handle = div().id(("dock-resize", side as usize)).absolute();
        let handle = match side {
            DockSide::Left => handle
                .top_0()
                .h_full()
                .left(edge)
                .w(px(HANDLE))
                .cursor(CursorStyle::ResizeLeftRight),
            DockSide::Right => handle
                .top_0()
                .h_full()
                .right(edge)
                .w(px(HANDLE))
                .cursor(CursorStyle::ResizeLeftRight),
            DockSide::Bottom => handle
                .left_0()
                .w_full()
                .bottom(edge)
                .h(px(HANDLE))
                .cursor(CursorStyle::ResizeUpDown),
        };
        handle
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    ws.start_dock_drag(side, e.position, window, cx);
                }),
            )
            .into_any_element()
    }

    /// While resizing a dock: follows the pointer anywhere in the window
    /// until the button is released (as [`Self::drag_tracker`]).
    pub(super) fn dock_drag_tracker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let drag = self.dock_drag?;
        let cursor = match drag.side {
            DockSide::Bottom => CursorStyle::ResizeUpDown,
            _ => CursorStyle::ResizeLeftRight,
        };
        let this = cx.weak_entity();
        Some(
            canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    window.set_window_cursor_style(cursor);
                    let on_move = this.clone();
                    window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let released = e.pressed_button != Some(MouseButton::Left);
                            let _ = on_move.update(cx, |ws, cx| {
                                ws.dock_drag_to(e.position, released, window, cx)
                            });
                        }
                    });
                    let on_up = this.clone();
                    window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                            let _ = on_up
                                .update(cx, |ws, cx| ws.dock_drag_to(e.position, true, window, cx));
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .into_any_element(),
        )
    }

    // ---- drawing ----

    /// The dock on `side`: its header over its shown panel's body, sized
    /// for its place in the frame. None while there is nothing to draw.
    pub(super) fn render_dock(
        &self,
        side: DockSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = self.shown_panel(side)?;
        let height = self.frame_height(window);
        let size = px(self.layout.size(side, height));
        let border = cx.theme().colors.border_variant;
        let body = match shown {
            PanelId::Resources => self
                .sidebar
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element(),
            PanelId::Tasks => self
                .tasks_panel
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element(),
            // The workspace's own rendering, not embedded cached.
            PanelId::Terminal => self.terminal_panel(window, cx),
        };
        let maximized = side == DockSide::Bottom && self.maximized();
        let dock = div()
            .id(("dock", side as usize))
            .debug_selector(|| {
                match side {
                    DockSide::Left => "dock-left",
                    DockSide::Right => "dock-right",
                    DockSide::Bottom => "dock-bottom",
                }
                .into()
            })
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_color(border)
            .child(self.dock_header(side, shown, cx))
            .child(div().flex_1().min_h_0().overflow_hidden().child(body));
        let dock = match side {
            DockSide::Left => dock.h_full().w(size).border_r_1(),
            DockSide::Right => dock.h_full().w(size).border_l_1(),
            DockSide::Bottom if maximized => dock.size_full(),
            DockSide::Bottom => dock.w_full().h(size).border_t_1(),
        };
        Some(dock.into_any_element())
    }

    /// A dock's header: a tab per drawn panel (a click activates it, a
    /// right click opens its menu) and the ⋯ button, the shown panel's
    /// menu.
    fn dock_header(
        &self,
        side: DockSide,
        shown: PanelId,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        let tabs = self.drawn_panels(side).into_iter().map(|panel| {
            let active = panel == shown;
            div()
                .id(("dock-tab", side as usize * 4 + panel as usize))
                .h_full()
                .px(px(10.))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_color(if active { c.text } else { muted })
                .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                .when(!active, |d| d.hover(|s| s.text_color(c.text)))
                .child(self.panel_label(panel, cx))
                .on_click(cx.listener(move |ws, _, window, cx| {
                    ws.activate_panel(panel, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |ws, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        ws.open_panel_menu(panel, e.position, window, cx);
                    }),
                )
        });
        let more = div()
            .id(("dock-more", side as usize))
            .flex_none()
            .h_full()
            .px(px(8.))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_color(muted)
            .hover(|s| s.text_color(c.text))
            .child("⋯")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |ws, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    ws.open_panel_menu(shown, e.position, window, cx);
                }),
            );
        div()
            .flex_none()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .bg(c.tab_bar_background)
            .border_b_1()
            .border_color(c.border_variant)
            .text_size(px(12.))
            .whitespace_nowrap()
            .child(div().flex_1().min_w_0().h_full().flex().children(tabs))
            .child(more)
    }
}
