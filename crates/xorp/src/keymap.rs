//! Terminal actions and their default key bindings.

use gpui::{App, KeyBinding, actions};

/// Key context of a focused `TerminalView`.
pub const TERMINAL_CONTEXT: &str = "Terminal";
/// Key context of a `TerminalView` whose find bar is open.
pub const TERMINAL_FIND_CONTEXT: &str = "Terminal FindBar";

actions!(
    terminal,
    [
        Copy,
        Paste,
        Find,
        FindNext,
        FindPrev,
        CloseFind,
        ClearScrollback,
        ScrollPageUp,
        ScrollPageDown,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let terminal = Some(TERMINAL_CONTEXT);
    let find_bar = Some("Terminal && FindBar");
    cx.bind_keys([
        KeyBinding::new("cmd-c", Copy, terminal),
        KeyBinding::new("cmd-v", Paste, terminal),
        KeyBinding::new("cmd-f", Find, terminal),
        KeyBinding::new("cmd-g", FindNext, terminal),
        KeyBinding::new("cmd-shift-g", FindPrev, terminal),
        KeyBinding::new("cmd-k", ClearScrollback, terminal),
        KeyBinding::new("shift-pageup", ScrollPageUp, terminal),
        KeyBinding::new("shift-pagedown", ScrollPageDown, terminal),
        KeyBinding::new("enter", FindNext, find_bar),
        KeyBinding::new("shift-enter", FindPrev, find_bar),
        KeyBinding::new("escape", CloseFind, find_bar),
    ]);
}
