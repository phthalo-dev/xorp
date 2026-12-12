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
    /// The normal screen's saved cursor `(x, y)` while the alternate screen
    /// is on; restored when the pane leaves the alternate screen.
    pub alternate_saved: Option<(u16, u16)>,
    pub cursor_visible: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub insert: bool,
    pub wrap: bool,
    pub mouse: MouseReport,
    pub sgr_mouse: bool,
    /// `?2004`. On when tmux did not say (see [`PaneModes::parse`]).
    pub bracketed_paste: bool,
    /// `(top, bottom)`, 0-based and inclusive.
    pub scroll_region: (u16, u16),
    /// Pane height in rows, from its layout rect. A scroll region of
    /// `(0, rows - 1)` is the full screen and needs no DECSTBM.
    pub rows: u16,
}

impl Default for PaneModes {
    /// A fresh terminal's modes, used when the pane's modes reply failed;
    /// bracketed paste is on, as for any unknown `bracket_paste_flag`.
    fn default() -> Self {
        PaneModes {
            cursor: (0, 0),
            alternate_on: false,
            alternate_saved: None,
            cursor_visible: true,
            app_cursor: false,
            app_keypad: false,
            insert: false,
            wrap: true,
            mouse: MouseReport::Off,
            sgr_mouse: false,
            bracketed_paste: true,
            scroll_region: (0, 0),
            rows: 0,
        }
    }
}

impl PaneModes {
    /// Parses a [`pane_modes`](crate::command::pane_modes) reply line. `rows`
    /// is left 0 for the caller to fill from the layout.
    ///
    /// The 18th field, `bracket_paste_flag`, is newer than tmux 3.5a, which
    /// expands it to nothing. Missing, empty or unreadable, it is unknown,
    /// and unknown seeds bracketed paste on: a shell that wants it gets it,
    /// and a multi-line paste never runs line by line. `0` is off, `1` on.
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split(' ').collect();
        if !(17..=18).contains(&fields.len()) {
            return None;
        }
        let bracketed_paste = fields.get(17).and_then(|f| f.parse::<u8>().ok()) != Some(0);
        let n = |i: usize| fields[i].parse::<u16>().ok();
        let b = |i: usize| fields[i].parse::<u8>().ok().map(|v| v != 0);
        // `mouse_any_flag` (10) only says some mouse mode is on.
        let mouse = if b(14)? {
            MouseReport::Any
        } else if b(9)? {
            MouseReport::Button
        } else if b(8)? {
            MouseReport::Standard
        } else {
            MouseReport::Off
        };
        let alternate_on = b(2)?;
        // UINT_MAX when there is no saved cursor; `n` rejects it.
        let alternate_saved = match (n(15), n(16)) {
            (Some(x), Some(y)) if alternate_on => Some((x, y)),
            _ => None,
        };
        Some(PaneModes {
            cursor: (n(0)?, n(1)?),
            alternate_on,
            alternate_saved,
            cursor_visible: b(3)?,
            app_cursor: b(4)?,
            app_keypad: b(5)?,
            insert: b(6)?,
            wrap: b(7)?,
            mouse,
            sgr_mouse: b(11)?,
            bracketed_paste,
            scroll_region: (n(12)?, n(13)?),
            rows: 0,
        })
    }
}

/// Escape sequences that put a fresh model into the pane's modes: DECCKM,
/// DECKPAM, IRM, DECAWM, mouse modes, bracketed paste, DECSTBM (only when the
/// region is not the full screen), cursor position, then cursor visibility last.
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
    let _ = write!(s, "\x1b[?2004{}", flag(modes.bracketed_paste));
    let (top, bottom) = modes.scroll_region;
    if (top, bottom) != (0, modes.rows.saturating_sub(1)) {
        let _ = write!(s, "\x1b[{};{}r", u32::from(top) + 1, u32::from(bottom) + 1);
    }
    let (x, y) = modes.cursor;
    let _ = write!(s, "\x1b[{};{}H", u32::from(y) + 1, u32::from(x) + 1);
    let _ = write!(s, "\x1b[?25{}", flag(modes.cursor_visible));
    s.into_bytes()
}

/// The captures in a pane's seed batch, in send order, as their `-a` flag.
/// Both are always sent, because whether the alternate screen is on is only
/// known from the modes reply in the same batch. When it is on, tmux's plain
/// capture returns the visible alternate screen and `-a` the saved normal
/// screen; when it is off, `-a` fails and the plain capture is the normal
/// screen. [`seed_bytes`] assembles by screen, so flipping the order here is
/// a one-line change.
pub(crate) const SEED_CAPTURES: [bool; 2] = [true, false];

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

/// One pane's seed: the normal-screen capture; if the alternate screen is
/// on, the normal screen's saved cursor, `?1049h`, cursor home and the
/// alternate capture; then [`mode_sequence`] and the held output.
///
/// `saved` is the `-a` capture and `active` the plain one.
pub(crate) fn seed_bytes(
    modes: &PaneModes,
    saved: &[Vec<u8>],
    active: &[Vec<u8>],
    held: &[u8],
) -> Vec<u8> {
    let (normal, alternate) = if modes.alternate_on {
        (saved, active)
    } else {
        (active, &[][..])
    };
    let mut out = join(normal);
    if modes.alternate_on {
        if let Some((x, y)) = modes.alternate_saved {
            // `?1049h` saves this cursor; leaving the alternate screen
            // restores it.
            out.extend(format!("\x1b[{};{}H", u32::from(y) + 1, u32::from(x) + 1).bytes());
        }
        // Reset SGR so `?1049h`'s saved cursor carries no capture colours, and
        // home the cursor: `?1049h` leaves it where it was.
        out.extend_from_slice(b"\x1b[m\x1b[?1049h\x1b[H");
        out.extend(join(alternate));
    }
    out.extend(mode_sequence(modes));
    out.extend_from_slice(held);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `pane_modes` row from before `bracket_paste_flag`: 17 fields.
    const OLD: &str = "3 4 0 1 0 0 0 1 0 0 0 0 0 23 0 4294967295 4294967295";

    fn parsed(line: &str) -> PaneModes {
        PaneModes::parse(line).unwrap_or_else(|| panic!("{line:?} did not parse"))
    }

    #[test]
    fn bracketed_paste_from_the_modes_row() {
        // tmux 3.5a has no `bracket_paste_flag`: it expands to nothing,
        // which is unknown, and unknown seeds bracketed paste on.
        let empty = parsed(&format!("{OLD} "));
        assert!(empty.bracketed_paste);
        assert_eq!(empty.cursor, (3, 4), "the other fields still parse");
        assert!(!parsed(&format!("{OLD} 0")).bracketed_paste);
        assert!(parsed(&format!("{OLD} 1")).bracketed_paste);
        // The old field count parses too, as unknown.
        assert!(parsed(OLD).bracketed_paste);
        assert_eq!(parsed(OLD).cursor, (3, 4));
        // A garbled value is unknown, not a failed row.
        assert!(parsed(&format!("{OLD} x")).bracketed_paste);
        assert_eq!(PaneModes::parse("1 2 3"), None);
    }

    #[test]
    fn mode_sequence_sets_bracketed_paste() {
        let on = PaneModes {
            bracketed_paste: true,
            ..PaneModes::default()
        };
        let off = PaneModes {
            bracketed_paste: false,
            ..PaneModes::default()
        };
        let has = |m: &PaneModes, s: &[u8]| mode_sequence(m).windows(s.len()).any(|w| w == s);
        assert!(has(&on, b"\x1b[?2004h") && !has(&on, b"\x1b[?2004l"));
        assert!(has(&off, b"\x1b[?2004l") && !has(&off, b"\x1b[?2004h"));
    }
}
