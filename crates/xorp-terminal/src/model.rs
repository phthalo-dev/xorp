use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Term, TermMode as AlacMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

use crate::search::SearchMatch;
use crate::selection::{GridPoint, SelectionKind, WORD_SEPARATORS};
use crate::snapshot::{CellFlags, GridSnapshot, SnapshotCell, TermColor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermEvent {
    Title(String),
    ResetTitle,
    Bell,
    /// Terminal response (e.g. a DSR reply) that must be sent to the remote side.
    PtyWrite(Vec<u8>),
    ClipboardStore(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseMode {
    Off,
    Click,
    Drag,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermMode {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub mouse_reporting: MouseMode,
    pub sgr_mouse: bool,
    pub alt_screen: bool,
}

#[derive(Clone, Default)]
struct EventProxy(Arc<Mutex<Vec<Event>>>);

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}

pub struct TerminalModel {
    term: Term<EventProxy>,
    processor: Processor,
    events: Arc<Mutex<Vec<Event>>>,
}

impl TerminalModel {
    pub fn new(size: TermSize, scrollback: usize) -> Self {
        let proxy = EventProxy::default();
        let events = proxy.0.clone();
        let config = Config {
            scrolling_history: scrollback,
            semantic_escape_chars: WORD_SEPARATORS.to_owned(),
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size, proxy),
            processor: Processor::new(),
            events,
        }
    }

    pub fn advance(&mut self, bytes: &[u8]) {
        self.processor.advance(&mut self.term, bytes);
    }

    pub fn resize(&mut self, size: TermSize) {
        self.term.resize(size);
    }

    /// The visible viewport, including any scroll offset.
    pub fn snapshot(&self) -> GridSnapshot {
        let grid = self.term.grid();
        let cols = grid.columns();
        let rows = grid.screen_lines();
        let offset = grid.display_offset();

        let blank = SnapshotCell {
            ch: ' ',
            zerowidth: None,
            fg: TermColor::Foreground,
            bg: TermColor::Background,
            flags: CellFlags::empty(),
            selected: false,
        };
        let selection = self.term.renderable_content().selection;
        let mut out = vec![vec![blank; cols]; rows];
        for indexed in grid.display_iter() {
            let line = indexed.point.line.0 + offset as i32;
            let (Ok(y), x) = (usize::try_from(line), indexed.point.column.0) else {
                continue;
            };
            if y < rows && x < cols {
                out[y][x] = convert_cell(indexed.cell);
                out[y][x].selected = selection.is_some_and(|r| r.contains(indexed.point));
            }
        }

        let cursor = if self.term.mode().contains(AlacMode::SHOW_CURSOR) {
            let p = self.term.renderable_content().cursor.point;
            usize::try_from(p.line.0 + offset as i32)
                .ok()
                .filter(|&y| y < rows)
                .map(|y| (p.column.0 as u16, y as u16))
        } else {
            None
        };

        GridSnapshot {
            size: TermSize {
                cols: cols as u16,
                rows: rows as u16,
            },
            rows: out,
            cursor,
            display_offset: offset,
        }
    }

    /// Scroll the viewport; positive moves up into history.
    pub fn scroll_lines(&mut self, delta: i32) {
        self.term.scroll_display(Scroll::Delta(delta));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// Drop all scrollback history (the live screen is kept) and any
    /// selection, which may have pointed into it.
    pub fn clear_scrollback(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
        self.term.grid_mut().clear_history();
        self.term.selection = None;
    }

    pub fn start_selection(&mut self, at: GridPoint, kind: SelectionKind) {
        let ty = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, self.clamp(at), Side::Left));
    }

    /// Extend the selection to `to`, inclusive of that cell and of the anchor
    /// cell, in either direction.
    pub fn extend_selection(&mut self, to: GridPoint) {
        let to = self.clamp(to);
        if let Some(sel) = self.term.selection.as_mut() {
            sel.update(to, Side::Right);
            // Re-side both ends by their order: Left/Right when dragging
            // forward, Right/Left when dragging back past the anchor. This
            // keeps the anchor alacritty already tracks (and rotates as output
            // scrolls) rather than a copy of it that would go stale.
            sel.include_all();
        }
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    /// All matches of `query` (literal; case-insensitive unless it contains an
    /// uppercase letter), oldest first.
    pub fn search(&mut self, query: &str) -> Vec<SearchMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        // RegexSearch applies the smart-case rule itself.
        let Ok(mut regex) = RegexSearch::new(&regex_escape(query)) else {
            return Vec::new();
        };
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), self.term.last_column());
        RegexIter::new(start, end, Direction::Right, &self.term, &mut regex)
            .map(|m| SearchMatch {
                start: GridPoint::from_point(*m.start()),
                end: GridPoint::from_point(*m.end()),
            })
            .collect()
    }

    /// Scroll so the match is visible, centring it when it was off-screen.
    pub fn reveal(&mut self, m: &SearchMatch) {
        let rows = self.term.screen_lines() as i32;
        let offset = self.term.grid().display_offset() as i32;
        let visible = |row: i32| row + offset >= 0 && row + offset < rows;
        if visible(m.start.row) && visible(m.end.row) {
            return;
        }
        let target = (rows / 2 - m.start.row).max(0);
        self.term.scroll_display(Scroll::Delta(target - offset));
    }

    /// Plain text of one row (0 = top of the live screen, negative =
    /// scrollback). Wide-char spacer cells and zero-width marks are skipped and
    /// trailing blanks trimmed; out-of-range rows give an empty string.
    pub fn line_text(&self, row: i32) -> String {
        let Some(cells) = self.row_cells(row) else {
            return String::new();
        };
        let mut s: String = cells
            .iter()
            .filter(|c| !is_spacer(c))
            .map(|c| c.c)
            .collect();
        s.truncate(s.trim_end_matches(' ').len());
        s
    }

    /// Map a grid column to the char index into `line_text(row)`. A column on
    /// the spacer half of a wide char maps to that char.
    pub fn col_to_char_index(&self, row: i32, col: u16) -> usize {
        let Some(cells) = self.row_cells(row) else {
            return col as usize;
        };
        let col = col as usize;
        let before = cells.iter().take(col).filter(|c| !is_spacer(c)).count();
        match cells.get(col) {
            Some(c) if is_spacer(c) => before.saturating_sub(1),
            _ => before,
        }
    }

    fn row_cells(&self, row: i32) -> Option<Vec<&Cell>> {
        let grid = self.term.grid();
        if row < self.term.topmost_line().0 || row > self.term.bottommost_line().0 {
            return None;
        }
        let line = &grid[Line(row)];
        Some((0..grid.columns()).map(|c| &line[Column(c)]).collect())
    }

    fn clamp(&self, p: GridPoint) -> Point {
        let mut pt = p.to_point();
        pt.line = pt.line.grid_clamp(&self.term, Boundary::Grid);
        pt.column = pt.column.min(self.term.last_column());
        pt
    }

    pub fn mode(&self) -> TermMode {
        let m = *self.term.mode();
        let mouse_reporting = if m.contains(AlacMode::MOUSE_MOTION) {
            MouseMode::Motion
        } else if m.contains(AlacMode::MOUSE_DRAG) {
            MouseMode::Drag
        } else if m.contains(AlacMode::MOUSE_REPORT_CLICK) {
            MouseMode::Click
        } else {
            MouseMode::Off
        };
        TermMode {
            app_cursor: m.contains(AlacMode::APP_CURSOR),
            bracketed_paste: m.contains(AlacMode::BRACKETED_PASTE),
            mouse_reporting,
            sgr_mouse: m.contains(AlacMode::SGR_MOUSE),
            alt_screen: m.contains(AlacMode::ALT_SCREEN),
        }
    }

    pub fn take_events(&mut self) -> Vec<TermEvent> {
        let raw = std::mem::take(&mut *self.events.lock().unwrap());
        raw.into_iter()
            .filter_map(|e| match e {
                Event::Title(t) => Some(TermEvent::Title(t)),
                Event::ResetTitle => Some(TermEvent::ResetTitle),
                Event::Bell => Some(TermEvent::Bell),
                Event::PtyWrite(s) => Some(TermEvent::PtyWrite(s.into_bytes())),
                Event::ClipboardStore(_, s) => Some(TermEvent::ClipboardStore(s)),
                _ => None,
            })
            .collect()
    }
}

fn is_spacer(c: &Cell) -> bool {
    c.flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn convert_cell(cell: &Cell) -> SnapshotCell {
    let f = cell.flags;
    let mut flags = CellFlags::empty();
    for (src, dst) in [
        (Flags::BOLD, CellFlags::BOLD),
        (Flags::DIM, CellFlags::DIM),
        (Flags::ITALIC, CellFlags::ITALIC),
        (Flags::ALL_UNDERLINES, CellFlags::UNDERLINE),
        (Flags::STRIKEOUT, CellFlags::STRIKEOUT),
        (Flags::INVERSE, CellFlags::INVERSE),
        (Flags::HIDDEN, CellFlags::HIDDEN),
        (Flags::WIDE_CHAR, CellFlags::WIDE),
        (Flags::WIDE_CHAR_SPACER, CellFlags::WIDE_SPACER),
        (Flags::LEADING_WIDE_CHAR_SPACER, CellFlags::WIDE_SPACER),
    ] {
        if f.intersects(src) {
            flags |= dst;
        }
    }
    let zerowidth = cell
        .zerowidth()
        .filter(|z| !z.is_empty())
        .map(|z| z.iter().collect());
    SnapshotCell {
        ch: cell.c,
        zerowidth,
        fg: convert_color(cell.fg),
        bg: convert_color(cell.bg),
        flags,
        selected: false,
    }
}

fn convert_color(c: Color) -> TermColor {
    match c {
        Color::Spec(rgb) => TermColor::Rgb(rgb.r, rgb.g, rgb.b),
        Color::Indexed(i) if i < 16 => TermColor::Named(i),
        Color::Indexed(i) => TermColor::Indexed(i),
        Color::Named(n) => {
            use NamedColor::*;
            match n {
                Black | Red | Green | Yellow | Blue | Magenta | Cyan | White | BrightBlack
                | BrightRed | BrightGreen | BrightYellow | BrightBlue | BrightMagenta
                | BrightCyan | BrightWhite => TermColor::Named(n as u8),
                DimBlack => TermColor::Named(Black as u8),
                DimRed => TermColor::Named(Red as u8),
                DimGreen => TermColor::Named(Green as u8),
                DimYellow => TermColor::Named(Yellow as u8),
                DimBlue => TermColor::Named(Blue as u8),
                DimMagenta => TermColor::Named(Magenta as u8),
                DimCyan => TermColor::Named(Cyan as u8),
                DimWhite => TermColor::Named(White as u8),
                Foreground | BrightForeground | DimForeground => TermColor::Foreground,
                Background | Cursor => TermColor::Background,
            }
        }
    }
}
