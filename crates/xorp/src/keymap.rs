//! App actions and their default key bindings.

use gpui::{App, KeyBinding, actions};

/// Key context of a focused `TerminalView`.
pub const TERMINAL_CONTEXT: &str = "Terminal";
/// Key context of a `TerminalView` whose find bar is open.
pub const TERMINAL_FIND_CONTEXT: &str = "Terminal FindBar";
/// Binding predicate matching [`TERMINAL_FIND_CONTEXT`]. A context lists
/// identifiers with spaces but a predicate needs `&&` (a space would parse as
/// an error), so the two strings differ; a test keeps them in step.
const TERMINAL_FIND_PREDICATE: &str = "Terminal && FindBar";
/// Key context of the connect screen.
pub const CONNECT_CONTEXT: &str = "Connect";
/// Key context of the single-line text input.
pub const TEXT_INPUT_CONTEXT: &str = "TextInput";
/// Key context of the host key prompt.
pub const HOST_KEY_PROMPT_CONTEXT: &str = "HostKeyPrompt";

actions!(xorp, [Quit]);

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
        Reconnect,
        BackToConnect,
    ]
);

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        Home,
        End,
        InputPaste,
        InputCopy,
        InputCut,
    ]
);

actions!(connect, [Submit, CancelConnect]);

actions!(host_key_prompt, [CancelPrompt, FocusNext, FocusPrev]);

pub fn bind_keys(cx: &mut App) {
    let terminal = Some(TERMINAL_CONTEXT);
    let find_bar = Some(TERMINAL_FIND_PREDICATE);
    let input = Some(TEXT_INPUT_CONTEXT);
    let connect = Some(CONNECT_CONTEXT);
    let prompt = Some(HOST_KEY_PROMPT_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-c", Copy, terminal),
        KeyBinding::new("cmd-v", Paste, terminal),
        KeyBinding::new("cmd-f", Find, terminal),
        KeyBinding::new("cmd-g", FindNext, terminal),
        KeyBinding::new("cmd-shift-g", FindPrev, terminal),
        KeyBinding::new("cmd-k", ClearScrollback, terminal),
        KeyBinding::new("shift-pageup", ScrollPageUp, terminal),
        KeyBinding::new("shift-pagedown", ScrollPageDown, terminal),
        KeyBinding::new("cmd-r", Reconnect, terminal),
        KeyBinding::new("cmd-shift-n", BackToConnect, terminal),
        KeyBinding::new("enter", FindNext, find_bar),
        KeyBinding::new("shift-enter", FindPrev, find_bar),
        KeyBinding::new("escape", CloseFind, find_bar),
        KeyBinding::new("backspace", Backspace, input),
        KeyBinding::new("delete", Delete, input),
        KeyBinding::new("left", Left, input),
        KeyBinding::new("right", Right, input),
        KeyBinding::new("shift-left", SelectLeft, input),
        KeyBinding::new("shift-right", SelectRight, input),
        KeyBinding::new("cmd-a", SelectAll, input),
        KeyBinding::new("home", Home, input),
        KeyBinding::new("cmd-left", Home, input),
        KeyBinding::new("end", End, input),
        KeyBinding::new("cmd-right", End, input),
        KeyBinding::new("cmd-v", InputPaste, input),
        KeyBinding::new("cmd-c", InputCopy, input),
        KeyBinding::new("cmd-x", InputCut, input),
        KeyBinding::new("enter", Submit, connect),
        KeyBinding::new("escape", CancelConnect, connect),
        // The prompt is outside the Connect and Terminal contexts and binds no Enter:
        // trusting takes a click, or Tab to the button and Enter/Space on it.
        KeyBinding::new("escape", CancelPrompt, prompt),
        KeyBinding::new("tab", FocusNext, prompt),
        KeyBinding::new("shift-tab", FocusPrev, prompt),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{KeyBindingContextPredicate, KeyContext};

    #[test]
    fn find_predicate_matches_find_context_only() {
        let pred = KeyBindingContextPredicate::parse(TERMINAL_FIND_PREDICATE).unwrap();
        let find = KeyContext::parse(TERMINAL_FIND_CONTEXT).unwrap();
        let plain = KeyContext::parse(TERMINAL_CONTEXT).unwrap();
        assert!(pred.eval(&[find]));
        assert!(!pred.eval(&[plain]));
    }
}
