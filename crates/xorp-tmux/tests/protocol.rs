use xorp_tmux::{
    Line, LineSplitter, Notification, PaneId, SessionId, WindowId, parse_line, unescape_output,
};

fn notif(line: &str) -> Notification {
    match parse_line(line.as_bytes(), false) {
        Line::Notification(n) => n,
        other => panic!("expected notification, got {other:?}"),
    }
}

#[test]
fn unescape_octal() {
    assert_eq!(unescape_output(b"a\\011b\\134c\\001"), b"a\tb\\c\x01");
}

#[test]
fn utf8_passes_through() {
    let s = "界é\u{1f600}".as_bytes();
    assert_eq!(unescape_output(s), s);
    assert_eq!(unescape_output(&[0x80, 0xff, 0xfe]), [0x80, 0xff, 0xfe]);
}

#[test]
fn splitter_handles_partial_lines() {
    let mut s = LineSplitter::default();
    assert!(s.push(b"%out").is_empty());
    let lines = s.push(b"put %1 x\n%win");
    assert_eq!(lines, vec![b"%output %1 x".to_vec()]);
    let lines = s.push(b"dow-add @1\r\n");
    assert_eq!(lines, vec![b"%window-add @1".to_vec()]);
}

#[test]
fn begin_end_block() {
    assert_eq!(
        parse_line(b"%begin 1 5 1", false),
        Line::Begin {
            time: 1,
            number: 5,
            flags: 1
        }
    );
    assert_eq!(
        parse_line(b"0: tmux* (1 panes)", true),
        Line::Body("0: tmux* (1 panes)".into())
    );
    // A %-line inside a block is body unless it's %end/%error.
    assert_eq!(
        parse_line(b"%output %1 x", true),
        Line::Body("%output %1 x".into())
    );
    assert_eq!(
        parse_line(b"%end 1 5 1", true),
        Line::End {
            time: 1,
            number: 5,
            flags: 1
        }
    );
    assert_eq!(
        parse_line(b"%error 1 5 1", true),
        Line::Error {
            time: 1,
            number: 5,
            flags: 1
        }
    );
}

#[test]
fn output_line() {
    assert_eq!(
        notif("%output %3 hi\\012"),
        Notification::Output {
            pane: PaneId(3),
            data: b"hi\n".to_vec()
        }
    );
}

#[test]
fn layout_change_line() {
    assert_eq!(
        notif("%layout-change @1 b25d,80x24,0,0,0 b25d,80x24,0,0,0 *"),
        Notification::LayoutChange {
            window: WindowId(1),
            layout: "b25d,80x24,0,0,0".into(),
            visible_layout: "b25d,80x24,0,0,0".into(),
            flags: "*".into(),
        }
    );
}

#[test]
fn window_renamed_keeps_spaces() {
    assert_eq!(
        notif("%window-renamed @2 my  shell"),
        Notification::WindowRenamed {
            window: WindowId(2),
            name: "my  shell".into()
        }
    );
}

#[test]
fn exit_with_and_without_reason() {
    assert_eq!(notif("%exit"), Notification::Exit(None));
    assert_eq!(
        notif("%exit server exited unexpectedly"),
        Notification::Exit(Some("server exited unexpectedly".into()))
    );
}

#[test]
fn other_simple_notifications() {
    assert_eq!(
        notif("%window-add @4"),
        Notification::WindowAdd(WindowId(4))
    );
    assert_eq!(
        notif("%window-close @4"),
        Notification::WindowClose(WindowId(4))
    );
    assert_eq!(
        notif("%session-changed $0 xorp"),
        Notification::SessionChanged {
            session: SessionId(0),
            name: "xorp".into()
        }
    );
    assert_eq!(
        notif("%session-window-changed $0 @1"),
        Notification::SessionWindowChanged {
            session: SessionId(0),
            window: WindowId(1)
        }
    );
    assert_eq!(
        notif("%window-pane-changed @0 %2"),
        Notification::WindowPaneChanged {
            window: WindowId(0),
            pane: PaneId(2)
        }
    );
    assert_eq!(notif("%sessions-changed"), Notification::SessionsChanged);
    assert_eq!(
        notif("%pane-mode-changed %5"),
        Notification::PaneModeChanged(PaneId(5))
    );
    assert_eq!(
        notif("%unlinked-window-add @9"),
        Notification::UnlinkedWindowAdd(WindowId(9))
    );
    assert_eq!(
        notif("%unlinked-window-close @9"),
        Notification::UnlinkedWindowClose(WindowId(9))
    );
}

#[test]
fn unknown_notification_is_other() {
    assert_eq!(notif("%pause %1"), Notification::Other("%pause %1".into()));
    // Malformed known notifications degrade to Other rather than panic.
    assert_eq!(
        notif("%output zzz"),
        Notification::Other("%output zzz".into())
    );
}

#[test]
fn transcripts_parse_without_other() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut seen = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("txt") {
            continue;
        }
        seen += 1;
        let bytes = std::fs::read(&path).unwrap();
        let mut splitter = LineSplitter::default();
        let (mut begins, mut closes) = (0, 0);
        let mut open: Option<u64> = None;
        let mut lines = splitter.push(&bytes);
        // Skip the `# tmux -V` header comment.
        assert!(lines[0].starts_with(b"# tmux "), "{path:?} lacks header");
        lines.remove(0);
        for raw in lines {
            match parse_line(&raw, open.is_some()) {
                Line::Begin { number, .. } => {
                    assert!(open.is_none(), "{path:?}: nested %begin");
                    open = Some(number);
                    begins += 1;
                }
                Line::End { number, .. } | Line::Error { number, .. } => {
                    assert_eq!(open, Some(number), "{path:?}");
                    open = None;
                    closes += 1;
                }
                Line::Body(_) => assert!(open.is_some(), "{path:?}: stray body"),
                Line::Notification(Notification::Other(s)) => {
                    assert!(
                        s.starts_with("%config-error") || s.starts_with("%message"),
                        "{path:?}: unexpected Other {s:?}"
                    );
                }
                Line::Notification(_) => {}
            }
        }
        assert_eq!(begins, closes, "{path:?}: unbalanced blocks");
    }
    assert!(seen >= 6, "expected at least 6 fixtures, saw {seen}");
}

#[test]
fn end_with_other_number_stays_body_when_block_number_known() {
    use xorp_tmux::parse_line_in;
    assert_eq!(
        parse_line_in(b"%end 1 9 1", Some(Some(5))),
        Line::Body("%end 1 9 1".into())
    );
    assert_eq!(
        parse_line_in(b"%end 1 5 1", Some(Some(5))),
        Line::End {
            time: 1,
            number: 5,
            flags: 1
        }
    );
}
