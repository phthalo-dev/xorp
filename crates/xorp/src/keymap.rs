//! App actions and their default key bindings.

use gpui::{App, KeyBinding, actions};

/// Key context of a focused `TerminalPane`.
pub const TERMINAL_CONTEXT: &str = "Terminal";
/// Key context of a `TerminalPane` whose find bar is open.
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
/// Key context of the workspace: the whole window once it holds a node.
pub const WORKSPACE_CONTEXT: &str = "Workspace";
/// Key context of the Terminal panel's body: its tab strip and the active
/// tab. Terminal commands (⌘T, ⌘W, ⌘D…) bind here, so they act only while
/// the panel has focus. Esc is never bound here: it goes to the shell.
pub const TERMINAL_PANEL_CONTEXT: &str = "TerminalPanel";
/// Key context of the centre: the selected row's overview. Nothing binds
/// here; ⌘W in particular never closes or hides an overview.
pub const CENTRE_CONTEXT: &str = "Centre";
/// Key context of the open session menu (the Terminal panel's `⌄`).
pub const SESSION_MENU_CONTEXT: &str = "SessionMenu";
/// Key context of the add-server form.
pub const ADD_SERVER_CONTEXT: &str = "AddServer";
/// Key context of the container picker overlay.
pub const CONTAINER_PICKER_CONTEXT: &str = "ContainerPicker";
/// Key context of the theme picker overlay.
pub const THEME_PICKER_CONTEXT: &str = "ThemePicker";
/// Key context of the focused sidebar tree.
pub const SIDEBAR_CONTEXT: &str = "Sidebar";
/// Key context of the open action menu (and its confirm).
pub const ACTION_MENU_CONTEXT: &str = "ActionMenu";
/// Key context of the focused tasks panel.
pub const TASKS_CONTEXT: &str = "TasksPanel";
/// Key context of the open panel menu (Dock left / right / bottom).
pub const PANEL_MENU_CONTEXT: &str = "PanelMenu";
/// Key context of the "Set SSH address…" form.
pub const SSH_ADDRESS_CONTEXT: &str = "SshAddress";
/// Key context of a focused guest overview.
pub const GUEST_DETAIL_CONTEXT: &str = "GuestDetail";
/// Key context of a guest overview's Config section (focus inside it).
pub const GUEST_CONFIG_CONTEXT: &str = "GuestConfig";
/// Key context of a snapshot rollback or delete confirm (focus on its
/// buttons).
pub const SNAPSHOT_CONFIRM_CONTEXT: &str = "SnapshotConfirm";

/// Key context of a focused node overview.
pub const NODE_DETAIL_CONTEXT: &str = "NodeDetail";
/// Key context of a focused server overview (its cluster health).
pub const SERVER_HEALTH_CONTEXT: &str = "ServerHealth";
/// Key context of anything with a chart range switch (the node overview,
/// a guest overview's Charts section): `1`…`5` pick the range.
pub const CHART_RANGE_CONTEXT: &str = "ChartRange";
/// Binding predicate for the range keys: never while a text field has
/// focus, where the digits are typing.
const CHART_RANGE_PREDICATE: &str = "ChartRange && !TextInput";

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
    ]
);

actions!(
    workspace,
    [
        NewTab,
        ClosePane,
        SplitRight,
        SplitDown,
        FocusLeft,
        FocusRight,
        FocusUp,
        FocusDown,
        PrevTab,
        NextTab,
        SelectTab1,
        SelectTab2,
        SelectTab3,
        SelectTab4,
        SelectTab5,
        SelectTab6,
        SelectTab7,
        SelectTab8,
        SelectTab9,
        AddServer,
        ContainerShell,
        ToggleResourcesDock,
        ToggleBottomDock,
        ToggleRightDock,
        ToggleMaximizeBottom,
        FocusSidebar,
        FocusTerminal,
    ]
);

actions!(panel_menu, [DockLeft, DockRight, DockBottom]);

actions!(tasks_panel, [TasksUp, TasksDown, TasksEnter, TasksEscape]);

actions!(
    guest_detail,
    [DetailSummary, DetailConfig, DetailSnapshots, DetailCharts]
);

actions!(
    chart_range,
    [RangeHour, RangeDay, RangeWeek, RangeMonth, RangeYear]
);

// ⌘⇧R in any overview (guest, node, server): its data again, at once.
actions!(overview, [Refresh]);

actions!(
    sidebar,
    [
        SidebarDetails,
        SidebarUp,
        SidebarDown,
        SidebarCollapse,
        SidebarExpand,
        SidebarEnter,
        SidebarEscape,
        SidebarBackspace,
        OpenActionMenu,
    ]
);

actions!(
    action_menu,
    [
        MenuStart,
        MenuShutdown,
        MenuStop,
        MenuReboot,
        MenuUp,
        MenuDown,
        MenuEnter,
        MenuClose,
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

actions!(
    container_picker,
    [PickerUp, PickerDown, PickerChoose, PickerClose]
);

/// The theme picker's actions. In their own module: the container picker's
/// `PickerUp` and `PickerDown` already have those names here.
pub mod theme_picker {
    use gpui::actions;

    actions!(
        theme_picker,
        [
            ToggleThemePicker,
            PickerUp,
            PickerDown,
            PickerConfirm,
            PickerCancel
        ]
    );
}

pub use theme_picker::ToggleThemePicker;

actions!(host_key_prompt, [CancelPrompt, FocusNext, FocusPrev]);

actions!(add_server, [SubmitServer, CancelServer]);

actions!(ssh_address, [SubmitAddress, CancelAddress]);

actions!(guest_config, [DiscardConfig, SaveConfig]);

actions!(
    guest_snapshots,
    [SnapshotConfirmPress, SnapshotConfirmCancel]
);

pub fn bind_keys(cx: &mut App) {
    let terminal = Some(TERMINAL_CONTEXT);
    let find_bar = Some(TERMINAL_FIND_PREDICATE);
    let input = Some(TEXT_INPUT_CONTEXT);
    let connect = Some(CONNECT_CONTEXT);
    let prompt = Some(HOST_KEY_PROMPT_CONTEXT);
    let workspace = Some(WORKSPACE_CONTEXT);
    let terminal_panel = Some(TERMINAL_PANEL_CONTEXT);
    let session_menu = Some(SESSION_MENU_CONTEXT);
    let picker = Some(CONTAINER_PICKER_CONTEXT);
    let themes = Some(THEME_PICKER_CONTEXT);
    let add_server = Some(ADD_SERVER_CONTEXT);
    let sidebar = Some(SIDEBAR_CONTEXT);
    let menu = Some(ACTION_MENU_CONTEXT);
    let tasks = Some(TASKS_CONTEXT);
    let panel_menu = Some(PANEL_MENU_CONTEXT);
    let ssh_address = Some(SSH_ADDRESS_CONTEXT);
    let detail = Some(GUEST_DETAIL_CONTEXT);
    let config = Some(GUEST_CONFIG_CONTEXT);
    let snapshot_confirm = Some(SNAPSHOT_CONFIRM_CONTEXT);
    let node_detail = Some(NODE_DETAIL_CONTEXT);
    let server_health = Some(SERVER_HEALTH_CONTEXT);
    let range = Some(CHART_RANGE_PREDICATE);
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        // ⌘K ⌘T must come before the terminal's ⌘K. GPUI 0.3
        // (`keymap.rs`, `resolve_bindings_for_input`) drops a pending chord
        // when an exact match with a higher binding index is enabled: in a
        // focused terminal ⌘K clears at once and nothing is left pending;
        // elsewhere ⌘K waits for the T.
        KeyBinding::new("cmd-k cmd-t", ToggleThemePicker, workspace),
        KeyBinding::new("cmd-c", Copy, terminal),
        KeyBinding::new("cmd-v", Paste, terminal),
        KeyBinding::new("cmd-f", Find, terminal),
        KeyBinding::new("cmd-g", FindNext, terminal),
        KeyBinding::new("cmd-shift-g", FindPrev, terminal),
        KeyBinding::new("cmd-k", ClearScrollback, terminal),
        KeyBinding::new("shift-pageup", ScrollPageUp, terminal),
        KeyBinding::new("shift-pagedown", ScrollPageDown, terminal),
        // Workspace bindings apply wherever focus is inside the window: a
        // panel, the centre or an overlay.
        KeyBinding::new("cmd-shift-n", AddServer, workspace),
        // Terminal commands act only while the Terminal panel has focus.
        KeyBinding::new("cmd-r", Reconnect, terminal_panel),
        KeyBinding::new("cmd-t", NewTab, terminal_panel),
        KeyBinding::new("cmd-w", ClosePane, terminal_panel),
        KeyBinding::new("cmd-d", SplitRight, terminal_panel),
        KeyBinding::new("cmd-shift-d", SplitDown, terminal_panel),
        KeyBinding::new("cmd-alt-left", FocusLeft, terminal_panel),
        KeyBinding::new("cmd-alt-right", FocusRight, terminal_panel),
        KeyBinding::new("cmd-alt-up", FocusUp, terminal_panel),
        KeyBinding::new("cmd-alt-down", FocusDown, terminal_panel),
        KeyBinding::new("cmd-shift-e", ContainerShell, terminal_panel),
        // ⌘1…⌘9 and the step keys select a Terminal tab from anywhere and
        // focus it.
        // ⌘⇧[ arrives as `[` with shift, or as the `{` it types: bind both.
        KeyBinding::new("cmd-shift-[", PrevTab, workspace),
        KeyBinding::new("cmd-{", PrevTab, workspace),
        KeyBinding::new("cmd-shift-]", NextTab, workspace),
        KeyBinding::new("cmd-}", NextTab, workspace),
        KeyBinding::new("cmd-1", SelectTab1, workspace),
        KeyBinding::new("cmd-2", SelectTab2, workspace),
        KeyBinding::new("cmd-3", SelectTab3, workspace),
        KeyBinding::new("cmd-4", SelectTab4, workspace),
        KeyBinding::new("cmd-5", SelectTab5, workspace),
        KeyBinding::new("cmd-6", SelectTab6, workspace),
        KeyBinding::new("cmd-7", SelectTab7, workspace),
        KeyBinding::new("cmd-8", SelectTab8, workspace),
        KeyBinding::new("cmd-9", SelectTab9, workspace),
        // Dock keys follow the panels: ⌘B is whichever dock holds
        // Resources.
        KeyBinding::new("cmd-b", ToggleResourcesDock, workspace),
        KeyBinding::new("cmd-j", ToggleBottomDock, workspace),
        KeyBinding::new("cmd-alt-b", ToggleRightDock, workspace),
        // ⌘B, ⌘⌥B, ⌘0 and ⌃` un-maximize: the dock they show would not be drawn.
        KeyBinding::new("cmd-shift-escape", ToggleMaximizeBottom, workspace),
        KeyBinding::new("cmd-0", FocusSidebar, workspace),
        KeyBinding::new("ctrl-`", FocusTerminal, workspace),
        // Tree keys act only while the sidebar has focus; other typing
        // there goes to its filter.
        KeyBinding::new("up", SidebarUp, sidebar),
        KeyBinding::new("down", SidebarDown, sidebar),
        KeyBinding::new("left", SidebarCollapse, sidebar),
        KeyBinding::new("right", SidebarExpand, sidebar),
        KeyBinding::new("enter", SidebarEnter, sidebar),
        KeyBinding::new("escape", SidebarEscape, sidebar),
        KeyBinding::new("backspace", SidebarBackspace, sidebar),
        KeyBinding::new("cmd-enter", OpenActionMenu, sidebar),
        KeyBinding::new("cmd-i", SidebarDetails, sidebar),
        // A guest overview's sections and refresh.
        KeyBinding::new("alt-1", DetailSummary, detail),
        KeyBinding::new("alt-2", DetailConfig, detail),
        KeyBinding::new("alt-3", DetailSnapshots, detail),
        KeyBinding::new("alt-4", DetailCharts, detail),
        // Any overview's refresh, and any chart range switch's keys.
        KeyBinding::new("cmd-shift-r", Refresh, detail),
        KeyBinding::new("cmd-shift-r", Refresh, node_detail),
        KeyBinding::new("cmd-shift-r", Refresh, server_health),
        KeyBinding::new("1", RangeHour, range),
        KeyBinding::new("2", RangeDay, range),
        KeyBinding::new("3", RangeWeek, range),
        KeyBinding::new("4", RangeMonth, range),
        KeyBinding::new("5", RangeYear, range),
        // Inside the Config section: Esc discards the edits, ⌘S saves.
        KeyBinding::new("escape", DiscardConfig, config),
        KeyBinding::new("cmd-s", SaveConfig, config),
        // A snapshot rollback or delete confirm: Enter presses the focused
        // button (Cancel at first), Esc cancels, Tab moves between them.
        KeyBinding::new("enter", SnapshotConfirmPress, snapshot_confirm),
        KeyBinding::new("escape", SnapshotConfirmCancel, snapshot_confirm),
        KeyBinding::new("tab", FocusNext, snapshot_confirm),
        KeyBinding::new("shift-tab", FocusPrev, snapshot_confirm),
        KeyBinding::new("up", TasksUp, tasks),
        KeyBinding::new("down", TasksDown, tasks),
        KeyBinding::new("enter", TasksEnter, tasks),
        KeyBinding::new("escape", TasksEscape, tasks),
        // The action menu: accelerators fire only enabled items; in its
        // confirm, Enter presses the focused button (Cancel at first).
        KeyBinding::new("s", MenuStart, menu),
        KeyBinding::new("d", MenuShutdown, menu),
        KeyBinding::new("t", MenuStop, menu),
        KeyBinding::new("r", MenuReboot, menu),
        KeyBinding::new("up", MenuUp, menu),
        KeyBinding::new("down", MenuDown, menu),
        KeyBinding::new("enter", MenuEnter, menu),
        KeyBinding::new("escape", MenuClose, menu),
        KeyBinding::new("tab", FocusNext, menu),
        KeyBinding::new("shift-tab", FocusPrev, menu),
        // The panel menu: L R B move the panel, Esc closes.
        KeyBinding::new("l", DockLeft, panel_menu),
        KeyBinding::new("r", DockRight, panel_menu),
        KeyBinding::new("b", DockBottom, panel_menu),
        KeyBinding::new("escape", MenuClose, panel_menu),
        KeyBinding::new("escape", MenuClose, session_menu),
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
        KeyBinding::new("up", PickerUp, picker),
        KeyBinding::new("down", PickerDown, picker),
        KeyBinding::new("enter", PickerChoose, picker),
        KeyBinding::new("escape", PickerClose, picker),
        KeyBinding::new("up", theme_picker::PickerUp, themes),
        KeyBinding::new("down", theme_picker::PickerDown, themes),
        KeyBinding::new("enter", theme_picker::PickerConfirm, themes),
        KeyBinding::new("escape", theme_picker::PickerCancel, themes),
        KeyBinding::new("enter", Submit, connect),
        KeyBinding::new("escape", CancelConnect, connect),
        // The certificate prompt is outside this context, like the host key
        // prompt is outside Connect's.
        KeyBinding::new("enter", SubmitServer, add_server),
        KeyBinding::new("escape", CancelServer, add_server),
        KeyBinding::new("enter", SubmitAddress, ssh_address),
        KeyBinding::new("escape", CancelAddress, ssh_address),
        KeyBinding::new("tab", FocusNext, add_server),
        KeyBinding::new("shift-tab", FocusPrev, add_server),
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

    /// Bound actions' names for `keys` typed with focus in `contexts`
    /// (outermost first).
    fn bound(keys: &'static str, contexts: &[&str]) -> Vec<&'static str> {
        let cx = gpui::TestAppContext::single();
        let stack: Vec<KeyContext> = contexts
            .iter()
            .map(|c| KeyContext::parse(c).unwrap())
            .collect();
        let input = [gpui::Keystroke::parse(keys).unwrap()];
        cx.update(move |cx| {
            bind_keys(cx);
            let keymap = cx.key_bindings();
            let (bindings, _) = keymap.borrow().bindings_for_input(&input, &stack);
            bindings.iter().map(|b| b.action().name()).collect()
        })
    }

    /// Esc in a focused terminal pane, inside the Terminal panel, is the
    /// shell's: nothing is bound to it there.
    #[test]
    fn escape_unbound_in_terminal_panel() {
        let pane = [WORKSPACE_CONTEXT, TERMINAL_PANEL_CONTEXT, TERMINAL_CONTEXT];
        assert_eq!(bound("escape", &pane), Vec::<&str>::new());
    }

    /// Terminal commands bind in the Terminal panel, not the workspace or
    /// the centre.
    #[test]
    fn terminal_commands_bind_in_the_panel() {
        let ws = [WORKSPACE_CONTEXT];
        let panel = [WORKSPACE_CONTEXT, TERMINAL_PANEL_CONTEXT];
        for key in [
            "cmd-t",
            "cmd-w",
            "cmd-d",
            "cmd-shift-d",
            "cmd-alt-left",
            "cmd-r",
            "cmd-shift-e",
        ] {
            assert_eq!(bound(key, &ws), Vec::<&str>::new(), "{key}");
            assert_eq!(bound(key, &panel).len(), 1, "{key}");
        }
        // ⌘W never closes or hides an overview.
        assert_eq!(
            bound("cmd-w", &[WORKSPACE_CONTEXT, CENTRE_CONTEXT]),
            Vec::<&str>::new()
        );
        assert_eq!(bound("ctrl-`", &ws), vec!["workspace::FocusTerminal"]);
        assert_eq!(bound("cmd-1", &ws), vec!["workspace::SelectTab1"]);
    }

    /// ⌘⇧R is the one shared refresh in each overview's context, and
    /// nothing outside them.
    #[test]
    fn cmd_shift_r_refreshes_in_each_overview() {
        for context in [
            GUEST_DETAIL_CONTEXT,
            NODE_DETAIL_CONTEXT,
            SERVER_HEALTH_CONTEXT,
        ] {
            let stack = [WORKSPACE_CONTEXT, CENTRE_CONTEXT, context];
            assert_eq!(
                bound("cmd-shift-r", &stack),
                vec!["overview::Refresh"],
                "{context}"
            );
        }
        assert_eq!(
            bound("cmd-shift-r", &[WORKSPACE_CONTEXT, CENTRE_CONTEXT]),
            Vec::<&str>::new()
        );
    }

    /// The range keys match in a chart range context, not with a text
    /// field focused inside it.
    #[test]
    fn range_keys_not_in_text_input() {
        let pred = KeyBindingContextPredicate::parse(CHART_RANGE_PREDICATE).unwrap();
        let tab = KeyContext::parse("NodeDetail ChartRange").unwrap();
        let input = KeyContext::parse(TEXT_INPUT_CONTEXT).unwrap();
        let ws = KeyContext::parse(WORKSPACE_CONTEXT).unwrap();
        assert!(pred.depth_of(&[ws.clone(), tab.clone()]).is_some());
        assert!(pred.depth_of(&[ws.clone(), tab, input]).is_none());
        assert!(pred.depth_of(&[ws]).is_none());
    }
}
