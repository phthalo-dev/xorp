//! Command-line builders for tmux control mode. Each returns one command line
//! without a trailing newline.

use std::fmt::Write as _;

use crate::protocol::{PaneId, WindowId};

/// Maximum bytes carried by one `send-keys -H` command.
pub const SEND_KEYS_CHUNK: usize = 512;

/// Which pane dimension `resize-pane` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Width,
    Height,
}

/// Quote one argument for the tmux command parser: always single-quoted, with
/// each `'` written as `'\''`.
pub fn quote(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for c in arg.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// `send-keys -H` commands carrying `bytes`, at most [`SEND_KEYS_CHUNK`] each.
pub fn send_keys(pane: PaneId, bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(SEND_KEYS_CHUNK)
        .map(|chunk| {
            let mut line = format!("send-keys -H -t {pane}");
            for b in chunk {
                let _ = write!(line, " {b:02x}");
            }
            line
        })
        .collect()
}

pub fn refresh_client_size(cols: u16, rows: u16) -> String {
    format!("refresh-client -C {cols}x{rows}")
}

pub fn set_window_size_latest() -> String {
    "set-option -t xorp window-size latest".to_string()
}

pub fn new_window(name: Option<&str>, command: Option<&str>) -> String {
    let mut line = format!("new-window -P -F {}", quote("#{window_id} #{pane_id}"));
    if let Some(name) = name {
        let _ = write!(line, " -n {}", quote(name));
    }
    if let Some(command) = command {
        let _ = write!(line, " {}", quote(command));
    }
    line
}

pub fn split_window(pane: PaneId, horizontal: bool) -> String {
    let flag = if horizontal { "-h" } else { "-v" };
    format!(
        "split-window {flag} -t {pane} -P -F {}",
        quote("#{pane_id}")
    )
}

pub fn kill_pane(pane: PaneId) -> String {
    format!("kill-pane -t {pane}")
}

pub fn kill_window(window: WindowId) -> String {
    format!("kill-window -t {window}")
}

pub fn resize_pane(pane: PaneId, axis: Axis, cells: u16) -> String {
    let flag = match axis {
        Axis::Width => "-x",
        Axis::Height => "-y",
    };
    format!("resize-pane -t {pane} {flag} {cells}")
}

pub fn select_pane(pane: PaneId) -> String {
    format!("select-pane -t {pane}")
}

pub fn capture_pane(pane: PaneId, alternate: bool) -> String {
    let mut line = format!("capture-pane -p -e -J -t {pane} -S -");
    if alternate {
        line.push_str(" -a");
    }
    line
}

fn format_fields(fields: &[&str]) -> String {
    let joined = fields
        .iter()
        .map(|f| format!("#{{{f}}}"))
        .collect::<Vec<_>>()
        .join(" ");
    quote(&joined)
}

/// Fields, space-separated: `window_id window_index window_layout window_active
/// window_name`. The name is last so it may contain spaces (parse with
/// `splitn(5, ' ')`). Space, not TAB: tmux replaces control characters in `-F`
/// output with `_`.
pub fn list_windows() -> String {
    format!(
        "list-windows -t xorp -F {}",
        format_fields(&[
            "window_id",
            "window_index",
            "window_layout",
            "window_active",
            "window_name",
        ])
    )
}

/// Pane discovery: `pane_id window_id pane_active`, space-separated. Modes
/// come from [`pane_modes`], sent in the same write as the pane's captures.
pub fn list_panes() -> String {
    format!(
        "list-panes -s -t xorp -F {}",
        format_fields(&["pane_id", "window_id", "pane_active"])
    )
}

/// One pane's modes, space-separated, in this order: `cursor_x cursor_y
/// alternate_on cursor_flag keypad_cursor_flag keypad_flag insert_flag
/// wrap_flag mouse_standard_flag mouse_button_flag mouse_any_flag
/// mouse_sgr_flag scroll_region_upper scroll_region_lower mouse_all_flag
/// alternate_saved_x alternate_saved_y bracket_paste_flag`. All are numbers,
/// except that older tmux (3.5a among them) has no `bracket_paste_flag` and
/// leaves the last field empty. `mouse_any_flag`
/// means "some mouse mode is on"; all-motion (`?1003`) is `mouse_all_flag`.
/// The alternate-saved cursor is `4294967295` when the alternate screen is
/// off.
pub fn pane_modes(pane: PaneId) -> String {
    format!(
        "display-message -p -t {pane} {}",
        format_fields(&[
            "cursor_x",
            "cursor_y",
            "alternate_on",
            "cursor_flag",
            "keypad_cursor_flag",
            "keypad_flag",
            "insert_flag",
            "wrap_flag",
            "mouse_standard_flag",
            "mouse_button_flag",
            "mouse_any_flag",
            "mouse_sgr_flag",
            "scroll_region_upper",
            "scroll_region_lower",
            "mouse_all_flag",
            "alternate_saved_x",
            "alternate_saved_y",
            "bracket_paste_flag",
        ])
    )
}
