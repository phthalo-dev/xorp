//! `TerminalView`: one SSH PTY session wired to a `TerminalModel` and drawn
//! with `TerminalElement`.
//!
//! Grid geometry is shared through `GridLayout`: an absolutely positioned
//! `canvas` laid over the `TerminalElement` gets exactly the element's
//! bounds; its prepaint stores `{origin, cell_metrics(window)}` in an
//! `Rc<Cell<_>>` the view reads for hit testing, and resizes the model and the
//! PTY when `size_for_bounds` changes. The element derives its own origin and
//! metrics from the same bounds and the same `cell_metrics`, so the two agree.
//! The canvas's paint registers the view as the window's input handler.
//!
//! Typed text arrives through `EntityInputHandler` (IME, dead keys); the
//! key-down listener only encodes keys `map_keystroke` claims.
//!
//! When the session ends the last screen stays visible, dimmed, under a
//! "Disconnected" banner. Reconnect (⌘R or the banner button) opens a new PTY
//! to the same `HostSpec` and swaps in a fresh model and channel.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    App, AsyncWindowContext, Bounds, ClipboardItem, Context, CursorStyle, ElementInputHandler,
    EntityInputHandler, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    ModifiersChangedEvent, MouseButton as GpuiMouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollEvent, StatefulInteractiveElement,
    Styled, Task, UTF16Selection, Window, canvas, div, point, px, size,
};
use xorp_ssh::{HostSpec, PtyChannel};
use xorp_terminal::{
    CellFlags, GridPoint, Key, Mods, MouseAction, MouseButton, SelectionKind, TermEvent, TermSize,
    TerminalModel, encode_key, encode_mouse, encode_paste, url_at,
};

use super::element::{TerminalElement, cell_metrics};
use super::find_bar::{FindState, Toward, render_find_bar};
use super::input::{
    MouseRoute, WheelRoute, map_keystroke, mouse_route, term_mods, wheel_lines, wheel_route,
};
use super::layout::{CellMetrics, point_to_cell, size_for_bounds};
use super::pump::{Batch, run_pump};
use crate::keymap::{
    ClearScrollback, CloseFind, Copy, Find, FindNext, FindPrev, Paste, Reconnect, ScrollPageDown,
    ScrollPageUp, TERMINAL_CONTEXT, TERMINAL_FIND_CONTEXT,
};
use crate::session::{self, error_message};
use crate::theme::TerminalTheme;

/// Size the PTY is opened with; the first layout corrects it.
pub const INITIAL_SIZE: TermSize = TermSize { cols: 80, rows: 24 };
const SCROLLBACK_LINES: usize = 10_000;
const SESSION_ENDED: &str = "session ended";
/// Opacity of the black veil over the screen while not connected.
const DIM: f32 = 0.45;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalStatus {
    Connecting,
    Connected,
    Disconnected(String),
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

pub struct TerminalView {
    /// The host as the user typed it, for messages and the window title.
    host: String,
    spec: HostSpec,
    model: TerminalModel,
    channel: Option<PtyChannel>,
    status: TerminalStatus,
    title: Option<String>,
    find: Option<FindState>,
    focus_handle: FocusHandle,
    theme: TerminalTheme,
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
    _pump: Task<()>,
    _reconnect: Option<Task<()>>,
}

impl TerminalView {
    pub fn new(
        channel: PtyChannel,
        host: String,
        spec: HostSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pump = Self::start_pump(&channel, window, cx);
        Self {
            host,
            spec,
            model: TerminalModel::new(INITIAL_SIZE, SCROLLBACK_LINES),
            channel: Some(channel),
            status: TerminalStatus::Connected,
            title: None,
            find: None,
            focus_handle: cx.focus_handle(),
            theme: TerminalTheme::default_dark(),
            grid: Rc::new(Cell::new(None)),
            size: INITIAL_SIZE,
            rendered_offset: 0,
            rendered_cursor: None,
            drag: None,
            wheel_accum: 0.,
            hover_link: None,
            marked_text: None,
            _pump: pump,
            _reconnect: None,
        }
    }

    fn start_pump(channel: &PtyChannel, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let events = channel.events.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (apply_cx, yield_cx) = (cx.clone(), cx.clone());
            run_pump(
                &events,
                move |batch| {
                    let mut cx = apply_cx.clone();
                    this.update_in(&mut cx, |view, window, cx| {
                        view.apply_batch(batch, window, cx);
                    })
                    .is_ok()
                },
                move || yield_to_ui(yield_cx.clone()),
            )
            .await;
        })
    }

    pub fn status(&self) -> &TerminalStatus {
        &self.status
    }

    fn reconnect(&mut self, _: &Reconnect, window: &mut Window, cx: &mut Context<Self>) {
        self.start_reconnect(window, cx);
    }

    /// Only from `Disconnected`; shows `Connecting` until the attempt ends.
    fn start_reconnect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.status, TerminalStatus::Disconnected(_)) {
            return;
        }
        let open = session::spawn_open(self.spec.clone(), self.size);
        self._reconnect = Some(cx.spawn_in(window, async move |this, cx| {
            let result = open.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view._reconnect = None;
                match result {
                    Ok(channel) => view.attach(channel, window, cx),
                    Err(e) => {
                        let message = error_message(&e, &view.host);
                        view.set_status(TerminalStatus::Disconnected(message), cx);
                    }
                }
            });
        }));
        self.set_status(TerminalStatus::Connecting, cx);
    }

    /// A fresh model and pump for a new channel, at the current grid size.
    fn attach(&mut self, channel: PtyChannel, window: &mut Window, cx: &mut Context<Self>) {
        self._pump = Self::start_pump(&channel, window, cx);
        self.model = TerminalModel::new(self.size, SCROLLBACK_LINES);
        channel.resize(self.size);
        self.channel = Some(channel);
        self.find = None;
        self.drag = None;
        self.hover_link = None;
        self.marked_text = None;
        self.wheel_accum = 0.;
        self.title = None;
        window.set_window_title(&self.host);
        self.set_status(TerminalStatus::Connected, cx);
    }

    pub fn set_status(&mut self, s: TerminalStatus, cx: &mut Context<Self>) {
        self.status = s;
        cx.notify();
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    fn apply_batch(&mut self, batch: Batch, window: &mut Window, cx: &mut Context<Self>) {
        if !batch.data.is_empty() {
            self.model.advance(&batch.data);
            self.hover_link = None;
        }
        for event in self.model.take_events() {
            match event {
                TermEvent::PtyWrite(bytes) => self.send(bytes),
                TermEvent::Title(title) => {
                    window.set_window_title(&title);
                    self.title = Some(title);
                }
                TermEvent::ResetTitle => {
                    window.set_window_title(&self.host);
                    self.title = None;
                }
                TermEvent::Bell => {}
                // TODO(M2): OSC 52 lets the remote side write the local
                // clipboard; that needs an opt-in security decision first.
                TermEvent::ClipboardStore(_) => {}
            }
        }
        if let Some(reason) = batch.closed {
            self.channel = None;
            self.drag = None;
            let reason = if reason.is_empty() {
                SESSION_ENDED.into()
            } else {
                reason
            };
            self.status = TerminalStatus::Disconnected(reason);
        }
        cx.notify();
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(channel) = &self.channel {
            channel.write(bytes);
        }
    }

    /// Called from layout with the size that fits the element's bounds.
    fn resize_grid(&mut self, size: TermSize, cx: &mut Context<Self>) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.model.resize(size);
        if let Some(channel) = &self.channel {
            channel.resize(size);
        }
        self.hover_link = None;
        cx.notify();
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

/// Upper bound on the wait for a frame, so output keeps flowing while the
/// window is hidden and the display link is paused.
const FRAME_WAIT_FALLBACK: Duration = Duration::from_millis(16);

/// Wait until the next frame has started (so the batch just applied gets
/// painted, and input queued meanwhile is handled), or `FRAME_WAIT_FALLBACK`,
/// whichever comes first. Paces the pump at the display rate during a flood.
async fn yield_to_ui(mut cx: AsyncWindowContext) {
    let (tx, rx) = async_channel::bounded::<()>(1);
    let frame_tx = tx.clone();
    let scheduled = cx.update(|window, _| {
        window.on_next_frame(move |_, _| {
            let _ = frame_tx.try_send(());
        });
    });
    if scheduled.is_err() {
        return; // window gone; the next apply fails and stops the pump
    }
    let timer = cx.background_executor().timer(FRAME_WAIT_FALLBACK);
    let _fallback = cx.background_executor().spawn(async move {
        timer.await;
        let _ = tx.try_send(());
    });
    let _ = rx.recv().await;
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TerminalView {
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

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let layout = canvas(
            move |bounds, window, cx| {
                let metrics = cell_metrics(window);
                grid.set(Some(GridLayout {
                    origin: bounds.origin,
                    metrics,
                }));
                let size = size_for_bounds(bounds.size, metrics);
                if size != current_size {
                    // Deferred past this frame: a notify during drawing would
                    // not schedule the re-render the new size needs.
                    window.defer(cx, move |_, cx| {
                        view.update(cx, |view, cx| view.resize_grid(size, cx));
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

        let (status, can_reconnect) = match &self.status {
            TerminalStatus::Connected => (None, false),
            TerminalStatus::Connecting => (Some("Connecting…".to_string()), false),
            TerminalStatus::Disconnected(reason) => (Some(format!("Disconnected: {reason}")), true),
        };
        let veil = status.is_some().then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(gpui::black().opacity(DIM))
        });

        div()
            .relative()
            .size_full()
            .bg(self.theme.background)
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
            .on_action(cx.listener(Self::reconnect))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_mouse_down(GpuiMouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(GpuiMouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_down(GpuiMouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_up(GpuiMouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(GpuiMouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(GpuiMouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(GpuiMouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(TerminalElement::new(snapshot, self.theme.clone(), focused))
            .child(layout)
            .children(veil)
            .children(
                self.find
                    .as_ref()
                    .map(|find| render_find_bar(find, &self.theme)),
            )
            .children(status.map(|text| {
                let button = can_reconnect.then(|| {
                    div()
                        .id("reconnect")
                        .flex_none()
                        .px(px(10.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .bg(self.theme.ansi[4].opacity(0.45))
                        .text_color(self.theme.ansi[15])
                        .cursor_pointer()
                        .child("Reconnect ⌘R")
                        // Keep the press from starting a selection underneath.
                        .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.start_reconnect(window, cx);
                        }))
                });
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
                    .cursor(CursorStyle::Arrow)
                    .child(
                        div()
                            .flex_1()
                            .children(text.lines().map(|l| div().child(l.to_owned()))),
                    )
                    .children(button)
            }))
    }
}
