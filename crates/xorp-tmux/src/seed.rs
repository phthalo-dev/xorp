//! Seeding a fresh pane model from tmux: pane modes as reported by
//! `list-panes`, the escape sequences that restore them, and the assembly of
//! a pane's seed bytes from its captures.

use std::fmt::Write as _;

/// Which mouse reporting mode an application in the pane turned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MouseReport {
    #[default]
    Off,
    /// `?1000`: presses and releases.
    Standard,
    /// `?1002`: also motion while a button is held.
    Button,
    /// `?1003`: all motion.
    Any,
}

/// A pane's terminal modes, from one `list_panes` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneModes {
    /// `(x, y)`, 0-based.
    pub cursor: (u16, u16),
    pub alternate_on: bool,
    pub cursor_visible: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub insert: bool,
    pub wrap: bool,
    pub mouse: MouseReport,
    pub sgr_mouse: bool,
    /// `(top, bottom)`, 0-based and inclusive.
    pub scroll_region: (u16, u16),
    /// Pane height in rows, from its layout rect. A scroll region of
    /// `(0, rows - 1)` is the full screen and needs no DECSTBM.
    pub rows: u16,
}

impl PaneModes {
    /// Parses the fields after `pane_id window_id` of a `list_panes` row:
    /// `cursor_x cursor_y alternate_on cursor_flag keypad_cursor_flag
    /// keypad_flag insert_flag wrap_flag mouse_standard_flag mouse_button_flag
    /// mouse_any_flag mouse_sgr_flag scroll_region_upper scroll_region_lower`.
    /// `rows` is left 0 for the caller to fill from the layout.
    pub(crate) fn parse(fields: &[&str]) -> Option<Self> {
        if fields.len() != 14 {
            return None;
        }
        let n = |i: usize| fields[i].parse::<u16>().ok();
        let b = |i: usize| n(i).map(|v| v != 0);
        let mouse = if b(10)? {
            MouseReport::Any
        } else if b(9)? {
            MouseReport::Button
        } else if b(8)? {
            MouseReport::Standard
        } else {
            MouseReport::Off
        };
        Some(PaneModes {
            cursor: (n(0)?, n(1)?),
            alternate_on: b(2)?,
            cursor_visible: b(3)?,
            app_cursor: b(4)?,
            app_keypad: b(5)?,
            insert: b(6)?,
            wrap: b(7)?,
            mouse,
            sgr_mouse: b(11)?,
            scroll_region: (n(12)?, n(13)?),
            rows: 0,
        })
    }
}

/// Escape sequences that put a fresh model into the pane's modes: DECCKM,
/// DECKPAM, IRM, DECAWM, mouse modes, DECSTBM (only when the region is not the
/// full screen), cursor position, then cursor visibility last.
///
/// It does not switch to the alternate screen: the seed does that itself,
/// before the alternate capture, because a second `?1049h` would clear it.
pub fn mode_sequence(modes: &PaneModes) -> Vec<u8> {
    let flag = |on: bool| if on { 'h' } else { 'l' };
    let mut s = String::new();
    s.push_str("\x1b[m");
    let _ = write!(s, "\x1b[?1{}", flag(modes.app_cursor));
    s.push_str(if modes.app_keypad { "\x1b=" } else { "\x1b>" });
    let _ = write!(s, "\x1b[4{}", flag(modes.insert));
    let _ = write!(s, "\x1b[?7{}", flag(modes.wrap));
    match modes.mouse {
        MouseReport::Off => s.push_str("\x1b[?1000l\x1b[?1002l\x1b[?1003l"),
        MouseReport::Standard => s.push_str("\x1b[?1000h"),
        MouseReport::Button => s.push_str("\x1b[?1002h"),
        MouseReport::Any => s.push_str("\x1b[?1003h"),
    }
    let _ = write!(s, "\x1b[?1006{}", flag(modes.sgr_mouse));
    let (top, bottom) = modes.scroll_region;
    if (top, bottom) != (0, modes.rows.saturating_sub(1)) {
        let _ = write!(s, "\x1b[{};{}r", u32::from(top) + 1, u32::from(bottom) + 1);
    }
    let (x, y) = modes.cursor;
    let _ = write!(s, "\x1b[{};{}H", u32::from(y) + 1, u32::from(x) + 1);
    let _ = write!(s, "\x1b[?25{}", flag(modes.cursor_visible));
    s.into_bytes()
}

/// Which screen a capture holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    /// The normal screen (with history when it is the active screen).
    Normal,
    /// The alternate screen.
    Alternate,
}

/// The captures to request for a pane, in send order, as `(screen, -a flag)`.
///
/// When the alternate screen is on, tmux's plain capture returns the visible
/// alternate screen and `-a` returns the saved normal screen. The order here
/// is only the request order; [`seed_bytes`] assembles by screen, so flipping
/// it is a one-line change.
pub(crate) fn capture_plan(alternate_on: bool) -> Vec<(Screen, bool)> {
    if alternate_on {
        vec![(Screen::Normal, true), (Screen::Alternate, false)]
    } else {
        vec![(Screen::Normal, false)]
    }
}

/// Joins captured lines with `\r\n` and no trailing `\r\n`, which would
/// scroll the seeded screen by a line.
fn join(lines: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(line);
    }
    out
}

/// One pane's seed: the normal capture; if the alternate screen is on,
/// `?1049h`, cursor home and the alternate capture; then [`mode_sequence`]
/// and the output held since the first capture began.
pub(crate) fn seed_bytes(
    modes: &PaneModes,
    normal: &[Vec<u8>],
    alternate: &[Vec<u8>],
    held: &[u8],
) -> Vec<u8> {
    let mut out = join(normal);
    if modes.alternate_on {
        // Reset SGR so `?1049h`'s saved cursor carries no capture colours, and
        // home the cursor: `?1049h` leaves it where it was.
        out.extend_from_slice(b"\x1b[m\x1b[?1049h\x1b[H");
        out.extend(join(alternate));
    }
    out.extend(mode_sequence(modes));
    out.extend_from_slice(held);
    out
}
