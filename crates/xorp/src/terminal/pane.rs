//! `TerminalPane`: one terminal screen, a `TerminalModel` drawn with
//! `TerminalElement`, with keyboard, mouse, selection, find and links. Where
//! its input goes is its `PaneIo`; who feeds it output (the plain shell's
//! pump, or a node's tmux session) is up to the owner, through `feed`.
//!
//! Grid geometry is shared through `GridLayout`: an absolutely positioned
//! `canvas` laid over the `TerminalElement` gets exactly the element's
//! bounds; its prepaint stores `{origin, cell_metrics(window)}` in an
//! `Rc<Cell<_>>` the pane reads for hit testing. The element derives its own
//! origin and metrics from the same bounds and the same `cell_metrics`, so
//! the two agree. The canvas's paint registers the pane as the window's input
//! handler.
//!
//! Grid size follows `GridSizing`: a PTY pane resizes the model and the PTY
//! when `size_for_bounds` changes, as in M1; a tmux pane's bounds never
//! choose its size, only `set_grid_size` (from the tmux layout) does.
//!
//! Typed text arrives through `EntityInputHandler` (IME, dead keys); the
//! key-down listener only encodes keys `map_keystroke` claims.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    ModifiersChangedEvent, MouseButton as GpuiMouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollEvent, Styled, Subscription,
    UTF16Selection, Window, canvas, div, point, px, size,
};
use xorp_terminal::{
    CellFlags, GridPoint, Key, Mods, MouseAction, MouseButton, SelectionKind, TermEvent, TermSize,
    TerminalModel, encode_key, encode_mouse, encode_paste, url_at,
};

use super::element::{TerminalElement, cell_metrics};
use super::find_bar::{FindState, Toward, render_find_bar};
use super::input::{
    MouseRoute, WheelRoute, map_keystroke, mouse_route, term_mods, wheel_lines, wheel_route,
};
use super::io::{PaneIo, forwards_pty_write};
use super::layout::{CellMetrics, point_to_cell, size_for_bounds};
use crate::keymap::{
    ClearScrollback, CloseFind, Copy, Find, FindNext, FindPrev, Paste, ScrollPageDown,
    ScrollPageUp, TERMINAL_CONTEXT, TERMINAL_FIND_CONTEXT,
};
use crate::theme::{ActiveThemeExt, TerminalTheme};

/// Size the PTY is opened with; the first layout corrects it.
pub const INITIAL_SIZE: TermSize = TermSize { cols: 80, rows: 24 };
const SCROLLBACK_LINES: usize = 10_000;
/// Opacity of the black veil over a dimmed screen.
const DIM: f32 = 0.45;

/// What the pane tells its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneEvent {
    /// The pane took keyboard focus.
    Focused,
    /// The remote side set the title; empty when it reset it, so the owner
    /// shows its default.
    TitleChanged(String),
}

/// Who chooses the grid size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridSizing {
    /// The pane's own bounds, at every layout (a PTY: M1 behavior).
    FromBounds,
    /// Only `set_grid_size` (a tmux pane: the tmux layout decides).
    External,
}

impl GridSizing {
    /// The sizing after switching to `io`. `Detached` keeps the current one,
    /// so a disconnected plain shell still follows its bounds and a
    /// disconnected tmux pane still waits for its layout.
    fn after(self, io: &PaneIo) -> Self {
        match io {
            PaneIo::Pty(_) => GridSizing::FromBounds,
            PaneIo::Tmux { .. } => GridSizing::External,
            PaneIo::Detached => self,
        }
    }
}

/// Where the grid is on screen, as last laid out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GridLayout {
    origin: Point<Pixels>,
    metrics: CellMetrics,
}

/// The gesture a held mouse button belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    Select,
    Report {
        button: MouseButton,
        last: GridPoint,
    },
}

/// A URL under the pointer while ⌘ is held.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HoverLink {
    row: i32,
    cols: Range<u16>,
    url: String,
}

pub struct TerminalPane {
    model: TerminalModel,
    io: PaneIo,
    sizing: GridSizing,
    /// A black veil over the screen (not over the find bar), set by the owner
    /// while not connected.
    dimmed: bool,
    find: Option<FindState>,
    focus_handle: FocusHandle,
    grid: Rc<Cell<Option<GridLayout>>>,
    size: TermSize,
    /// Display offset and cursor of the last rendered frame; hit tests use
    /// what the user saw.
    rendered_offset: usize,
    rendered_cursor: Option<(u16, u16)>,
    drag: Option<Drag>,
    wheel_accum: f32,
    hover_link: Option<HoverLink>,
    /// IME composition in progress (not drawn in M1).
    marked_text: Option<String>,
    _focus_subscription: Subscription,
    /// Tests: how many times ⌘K cleared the scrollback.
    #[cfg(test)]
    pub(crate) scrollback_clears: usize,
}

impl EventEmitter<PaneEvent> for TerminalPane {}

impl TerminalPane {
    /// A pane at `size`. A PTY in `io` must already be at that size.
    pub fn new(io: PaneIo, size: TermSize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let focus_subscription = cx.on_focus(&focus_handle, window, |_, _, cx| {
            cx.emit(PaneEvent::Focused)
        });
        Self {
            model: TerminalModel::new(size, SCROLLBACK_LINES),
            sizing: GridSizing::FromBounds.after(&io),
            io,
            dimmed: false,
            find: None,
            focus_handle,
            grid: Rc::new(Cell::new(None)),
            size,
            rendered_offset: 0,
            rendered_cursor: None,
            drag: None,
            wheel_accum: 0.,
            hover_link: None,
            marked_text: None,
            _focus_subscription: focus_subscription,
            #[cfg(test)]
            scrollback_clears: 0,
        }
    }

    /// Feed output bytes; handles TermEvents (PtyWrite only for PaneIo::Pty).
    pub fn feed(&mut self, bytes: &[u8], _window: &mut Window, cx: &mut Context<Self>) {
        if !bytes.is_empty() {
            self.model.advance(bytes);
            self.hover_link = None;
        }
        for event in self.model.take_events() {
            match event {
                TermEvent::PtyWrite(bytes) => {
                    if forwards_pty_write(&self.io) {
                        self.send(bytes);
                    }
                }
                TermEvent::Title(title) => cx.emit(PaneEvent::TitleChanged(title)),
                TermEvent::ResetTitle => cx.emit(PaneEvent::TitleChanged(String::new())),
                TermEvent::Bell => {}
                // TODO(M2): OSC 52 lets the remote side write the local
                // clipboard; that needs an opt-in security decision first.
                TermEvent::ClipboardStore(_) => {}
            }
        }
        cx.notify();
    }

    /// The model takes this size; the PTY is told only for PaneIo::Pty.
    pub fn set_grid_size(&mut self, size: TermSize, cx: &mut Context<Self>) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.model.resize(size);
        if let PaneIo::Pty(channel) = &self.io {
            channel.resize(size);
        }
        self.hover_link = None;
        cx.notify();
    }

    /// Switch where input goes. A PTY is told the current grid size; any
    /// gesture in progress ends.
    pub fn set_io(&mut self, io: PaneIo) {
        if let PaneIo::Pty(channel) = &io {
            channel.resize(self.size);
        }
        self.sizing = self.sizing.after(&io);
        self.io = io;
        self.drag = None;
    }

    /// Fresh model, for re-seeding: scrollback, find, selection, hover and
    /// any composition are gone; the size stays.
    pub fn replace_model(&mut self, cx: &mut Context<Self>) {
        self.model = TerminalModel::new(self.size, SCROLLBACK_LINES);
        self.find = None;
        self.drag = None;
        self.hover_link = None;
        self.marked_text = None;
        self.wheel_accum = 0.;
        cx.notify();
    }

    pub fn size(&self) -> TermSize {
        self.size
    }

    /// Veil the screen (the find bar stays clear), as while disconnected.
    pub fn set_dimmed(&mut self, dimmed: bool, cx: &mut Context<Self>) {
        if self.dimmed != dimmed {
            self.dimmed = dimmed;
            cx.notify();
        }
    }

    /// Close the find bar, if open.
    pub fn dismiss_find(&mut self, cx: &mut Context<Self>) {
        if self.find.take().is_some() {
            cx.notify();
        }
    }

    fn send(&self, bytes: Vec<u8>) {
        self.io.send(bytes);
    }

    fn cell_at(&self, pos: Point<Pixels>, display_offset: usize) -> Option<GridPoint> {
        let g = self.grid.get()?;
        Some(point_to_cell(
            pos,
            g.origin,
            g.metrics,
            self.size,
            display_offset,
        ))
    }

    // Keyboard ---------------------------------------------------------------

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mapped = map_keystroke(&event.keystroke);
        if self.find.is_some() {
            // The bar captures keys; plain text reaches it via the input
            // handler. Enter, Escape and ⌘ keys are bound actions.
            if event.keystroke.key == "backspace" && !event.keystroke.modifiers.platform {
                if let Some(find) = &mut self.find {
                    find.query.pop();
                }
                self.run_search(cx);
            }
            if mapped.is_some() {
                cx.stop_propagation();
            }
            return;
        }
        let Some((key, mods)) = mapped else {
            return;
        };
        if let Some(bytes) = encode_key(key, mods, &self.model.mode()) {
            self.model.scroll_to_bottom();
            self.send(bytes);
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.query.push_str(text);
            self.run_search(cx);
            return;
        }
        let mode = self.model.mode();
        let bytes: Vec<u8> = text
            .chars()
            .filter_map(|c| encode_key(Key::Char(c), Mods::default(), &mode))
            .flatten()
            .collect();
        if !bytes.is_empty() {
            self.model.scroll_to_bottom();
            self.send(bytes);
            cx.notify();
        }
    }

    // Actions ----------------------------------------------------------------

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.model.selection_text().filter(|t| !t.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    /// One paste, bracketed when the remote side asked for it.
    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.find {
            find.query.push_str(text.lines().next().unwrap_or_default());
            self.run_search(cx);
            return;
        }
        self.model.scroll_to_bottom();
        self.send(encode_paste(text, &self.model.mode()));
        cx.notify();
    }

    fn open_find(&mut self, _: &Find, _: &mut Window, cx: &mut Context<Self>) {
        if self.find.is_none() {
            self.find = Some(FindState::default());
            cx.notify();
        }
    }

    fn close_find(&mut self, _: &CloseFind, _: &mut Window, cx: &mut Context<Self>) {
        self.find = None;
        cx.notify();
    }

    /// Enter / ⌘G: the next match up, toward older output (as in iTerm2 and
    /// Terminal.app, since a new query starts at the newest).
    fn find_next(&mut self, _: &FindNext, _: &mut Window, cx: &mut Context<Self>) {
        self.step_find(Toward::Older, cx);
    }

    /// ⇧Enter / ⇧⌘G: back down toward newer output.
    fn find_prev(&mut self, _: &FindPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.step_find(Toward::Newer, cx);
    }

    /// New query: search and jump to the newest match.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        let matches = self.model.search(&find.query);
        find.set_matches(matches);
        let current = find.current();
        self.highlight(current);
        cx.notify();
    }

    fn step_find(&mut self, toward: Toward, cx: &mut Context<Self>) {
        let Some(find) = &mut self.find else {
            return;
        };
        // Output since the last search shifts rows; re-run before moving.
        let matches = self.model.search(&find.query);
        find.refresh_matches(matches);
        let current = find.step(toward);
        self.highlight(current);
        cx.notify();
    }

    fn highlight(&mut self, m: Option<xorp_terminal::SearchMatch>) {
        match m {
            Some(m) => {
                self.model.start_selection(m.start, SelectionKind::Simple);
                self.model.extend_selection(m.end);
                self.model.reveal(&m);
            }
            None => self.model.clear_selection(),
        }
    }

    fn clear_scrollback(&mut self, _: &ClearScrollback, _: &mut Window, cx: &mut Context<Self>) {
        self.model.clear_scrollback();
        #[cfg(test)]
        {
            self.scrollback_clears += 1;
        }
        if let Some(find) = &mut self.find {
            let matches = self.model.search(&find.query);
            find.refresh_matches(matches);
        }
        cx.notify();
    }

    fn scroll_page_up(&mut self, _: &ScrollPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.model.scroll_lines(i32::from(self.size.rows));
        cx.notify();
    }

    fn scroll_page_down(&mut self, _: &ScrollPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.model.scroll_lines(-i32::from(self.size.rows));
        cx.notify();
    }

    // Mouse ------------------------------------------------------------------

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let button = match event.button {
            GpuiMouseButton::Left => MouseButton::Left,
            GpuiMouseButton::Middle => MouseButton::Middle,
            GpuiMouseButton::Right => MouseButton::Right,
            _ => return,
        };
        if button == MouseButton::Left && event.modifiers.platform {
            if let Some(link) = self.link_at(event.position) {
                cx.open_url(&link.url);
            }
            return;
        }
        let mode = self.model.mode();
        match mouse_route(&mode, event.modifiers.shift, self.rendered_offset) {
            MouseRoute::Select if button == MouseButton::Left => {
                let Some(at) = self.cell_at(event.position, self.rendered_offset) else {
                    return;
                };
                let kind = match event.click_count {
                    0 | 1 => SelectionKind::Simple,
                    2 => SelectionKind::Word,
                    _ => SelectionKind::Line,
                };
                self.model.start_selection(at, kind);
                self.drag = Some(Drag::Select);
                cx.notify();
            }
            MouseRoute::Select => {}
            MouseRoute::Report => {
                // Reporting only happens on the live screen (offset 0).
                let Some(at) = self.cell_at(event.position, 0) else {
                    return;
                };
                let mods = term_mods(&event.modifiers);
                if let Some(bytes) = encode_mouse(button, MouseAction::Press, at, mods, &mode) {
                    self.send(bytes);
                }
                self.drag = Some(Drag::Report { button, last: at });
            }
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.update_hover(event.position, event.modifiers.platform, cx);
        if event.pressed_button.is_none() {
            return;
        }
        match self.drag {
            Some(Drag::Select) => {
                if let Some(at) = self.cell_at(event.position, self.rendered_offset) {
                    self.model.extend_selection(at);
                    cx.notify();
                }
            }
            Some(Drag::Report { button, last }) => {
                let Some(at) = self.cell_at(event.position, 0) else {
                    return;
                };
                if at == last {
                    return;
                }
                self.drag = Some(Drag::Report { button, last: at });
                let mode = self.model.mode();
                let mods = term_mods(&event.modifiers);
                if let Some(bytes) = encode_mouse(button, MouseAction::Drag, at, mods, &mode) {
                    self.send(bytes);
                }
            }
            None => {}
        }
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some(Drag::Report { button, last }) = self.drag.take() {
            let at = self.cell_at(event.position, 0).unwrap_or(last);
            let mods = term_mods(&event.modifiers);
            let mode = self.model.mode();
            if let Some(bytes) = encode_mouse(button, MouseAction::Release, at, mods, &mode) {
                self.send(bytes);
            }
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self.grid.get().map_or(px(16.), |g| g.metrics.height);
        let delta = event.delta.pixel_delta(line_height).y;
        let lines = wheel_lines(&mut self.wheel_accum, delta.into(), line_height.into());
        if lines == 0 {
            return;
        }
        let mode = self.model.mode();
        let count = lines.unsigned_abs() as usize;
        match wheel_route(&mode, event.modifiers.shift, self.rendered_offset) {
            WheelRoute::Scrollback => {
                self.model.scroll_lines(lines);
                cx.notify();
            }
            WheelRoute::Report => {
                let Some(at) = self.cell_at(event.position, 0) else {
                    return;
                };
                let button = if lines > 0 {
                    MouseButton::WheelUp
                } else {
                    MouseButton::WheelDown
                };
                let mods = term_mods(&event.modifiers);
                if let Some(bytes) = encode_mouse(button, MouseAction::Press, at, mods, &mode) {
                    self.send(bytes.repeat(count));
                }
            }
            WheelRoute::ArrowKeys => {
                let key = if lines > 0 { Key::Up } else { Key::Down };
                if let Some(bytes) = encode_key(key, Mods::default(), &mode) {
                    self.send(bytes.repeat(count));
                }
            }
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_hover(window.mouse_position(), event.modifiers.platform, cx);
    }

    // Links ------------------------------------------------------------------

    fn update_hover(&mut self, pos: Point<Pixels>, cmd: bool, cx: &mut Context<Self>) {
        let link = if cmd {
            if let (Some(link), Some(at)) =
                (&self.hover_link, self.cell_at(pos, self.rendered_offset))
                && link.row == at.row
                && link.cols.contains(&at.col)
            {
                return;
            }
            self.link_at(pos)
        } else {
            None
        };
        if link != self.hover_link {
            self.hover_link = link;
            cx.notify();
        }
    }

    fn link_at(&self, pos: Point<Pixels>) -> Option<HoverLink> {
        let at = self.cell_at(pos, self.rendered_offset)?;
        let line = self.model.line_text(at.row);
        let index = self.model.col_to_char_index(at.row, at.col);
        let (chars, url) = url_at(&line, index)?;
        let in_link = |c: &u16| chars.contains(&self.model.col_to_char_index(at.row, *c));
        let first = (0..self.size.cols).find(in_link)?;
        let last = (first..self.size.cols).rev().find(in_link).unwrap_or(first);
        Some(HoverLink {
            row: at.row,
            cols: first..last + 1,
            url,
        })
    }

    fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let g = self.grid.get()?;
        let (col, row) = self.rendered_cursor.unwrap_or((0, 0));
        Some(Bounds::new(
            point(
                g.origin.x + g.metrics.width * f32::from(col),
                g.origin.y + g.metrics.height * f32::from(row),
            ),
            size(g.metrics.width, g.metrics.height),
        ))
    }
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self
            .marked_text
            .as_ref()
            .map_or(0, |t| t.encode_utf16().count());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_text
            .as_ref()
            .map(|t| 0..t.encode_utf16().count())
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.paste_text(&text, cx);
        }
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_text = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        self.commit_text(text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_text = (!new_text.is_empty()).then(|| new_text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        self.cursor_bounds()
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = cx.theme().clone();
        let theme = TerminalTheme::from_theme(&active);
        let mut snapshot = self.model.snapshot();
        self.rendered_offset = snapshot.display_offset;
        self.rendered_cursor = snapshot.cursor;
        if let Some(link) = &self.hover_link {
            let y = i64::from(link.row) + snapshot.display_offset as i64;
            if let Some(row) = usize::try_from(y)
                .ok()
                .and_then(|y| snapshot.rows.get_mut(y))
            {
                for cell in row
                    .iter_mut()
                    .skip(usize::from(link.cols.start))
                    .take(link.cols.len())
                {
                    cell.flags |= CellFlags::UNDERLINE;
                }
            }
        }

        let focused = self.focus_handle.is_focused(window);
        let key_context = if self.find.is_some() {
            TERMINAL_FIND_CONTEXT
        } else {
            TERMINAL_CONTEXT
        };
        let cursor = if self.hover_link.is_some() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };

        let view = cx.entity();
        let input_view = view.clone();
        let grid = self.grid.clone();
        let focus = self.focus_handle.clone();
        let current_size = self.size;
        // Only a pane that sizes from its bounds resizes itself at layout; a
        // tmux pane's size comes from `set_grid_size` alone.
        let from_bounds = self.sizing == GridSizing::FromBounds;
        let layout = canvas(
            move |bounds, window, cx| {
                let metrics = cell_metrics(window);
                grid.set(Some(GridLayout {
                    origin: bounds.origin,
                    metrics,
                }));
                let size = size_for_bounds(bounds.size, metrics);
                if from_bounds && size != current_size {
                    // Deferred past this frame: a notify during drawing would
                    // not schedule the re-render the new size needs.
                    window.defer(cx, move |_, cx| {
                        view.update(cx, |view, cx| view.set_grid_size(size, cx));
                    });
                }
            },
            move |bounds, (), window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, input_view), cx);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let veil = self.dimmed.then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                // A scrim over the whole screen: no theme role for it.
                .bg(gpui::black().opacity(DIM))
        });

        div()
            .relative()
            .size_full()
            .bg(theme.background)
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .cursor(cursor)
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::open_find))
            .on_action(cx.listener(Self::close_find))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_action(cx.listener(Self::clear_scrollback))
            .on_action(cx.listener(Self::scroll_page_up))
            .on_action(cx.listener(Self::scroll_page_down))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_down(GpuiMouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(GpuiMouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(GpuiMouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_up(GpuiMouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(GpuiMouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(GpuiMouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(GpuiMouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(GpuiMouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(GpuiMouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(TerminalElement::new(snapshot, theme.clone(), focused))
            .child(layout)
            .children(veil)
            .children(
                self.find
                    .as_ref()
                    .map(|find| render_find_bar(find, &active.colors)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::io::TmuxSink;
    use xorp_tmux::PaneId;

    #[test]
    fn tmux_panes_never_size_from_bounds() {
        let (tx, _rx) = async_channel::unbounded();
        let tmux = PaneIo::Tmux {
            pane: PaneId(1),
            sink: TmuxSink::new(tx),
        };
        assert_eq!(GridSizing::FromBounds.after(&tmux), GridSizing::External);
        // Detaching keeps whoever was sizing the grid.
        let detached = PaneIo::Detached;
        assert_eq!(GridSizing::External.after(&detached), GridSizing::External);
        assert_eq!(
            GridSizing::FromBounds.after(&detached),
            GridSizing::FromBounds
        );
    }

    /// Embedded cached (as the workspace and plain shell do), a pane is
    /// redrawn when it notifies, not when its host does.
    #[test]
    fn a_cached_pane_redraws_on_its_own_notify_only() {
        use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};

        struct Host {
            pane: Entity<TerminalPane>,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    self.pane
                        .clone()
                        .cached(gpui::StyleRefinement::default().size_full()),
                )
            }
        }

        let mut cx = TestAppContext::single();
        let window = cx.add_window(|window, cx| {
            let size = TermSize { cols: 80, rows: 24 };
            let pane = cx.new(|cx| TerminalPane::new(PaneIo::Detached, size, window, cx));
            Host { pane }
        });
        let host = window.root(&mut cx).unwrap();
        let pane = host.read_with(&cx, |h, _| h.pane.clone());
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.run_until_parked();
        let cursor = |vcx: &mut VisualTestContext| pane.read_with(vcx, |p, _| p.rendered_cursor);
        let start = cursor(&mut vcx);

        // The model moves without a notify: a host redraw reuses the pane.
        pane.update(&mut vcx, |p, _| p.model.advance(b"hello"));
        host.update(&mut vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(cursor(&mut vcx), start, "not redrawn for its host");

        pane.update(&mut vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_ne!(cursor(&mut vcx), start, "redrawn on its own notify");
    }
}
