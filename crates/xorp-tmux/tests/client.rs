use xorp_tmux::{
    ClientEvent, ControlClient, MouseReport, PaneId, PaneModes, WindowId, capture_pane, list_panes,
    list_windows, mode_sequence, set_window_size_latest,
};

/// Feeds `lines` (each terminated with `\n`) and returns events and commands.
fn feed(c: &mut ControlClient, lines: &[&str]) -> (Vec<ClientEvent>, String) {
    let mut bytes = Vec::new();
    for l in lines {
        bytes.extend_from_slice(l.as_bytes());
        bytes.push(b'\n');
    }
    let (events, cmds) = c.feed(&bytes);
    (events, String::from_utf8(cmds).unwrap())
}

fn output_of(events: &[ClientEvent], pane: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for e in events {
        if let ClientEvent::PaneOutput { pane: p, data } = e
            && *p == PaneId(pane)
        {
            out.extend_from_slice(data);
        }
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// One pane row for the `list_panes` reply: `%id @win cx cy alt`, other modes
/// default (cursor visible, wrap on, full scroll region of `rows`).
fn pane_row(pane: u32, win: u32, cx: u16, cy: u16, alt: bool, rows: u16) -> String {
    format!(
        "%{pane} @{win} {cx} {cy} {} 1 0 0 0 1 0 0 0 0 0 {}",
        u8::from(alt),
        rows - 1
    )
}

fn modes(cx: u16, cy: u16, alt: bool, rows: u16) -> PaneModes {
    PaneModes {
        cursor: (cx, cy),
        alternate_on: alt,
        cursor_visible: true,
        app_cursor: false,
        app_keypad: false,
        insert: false,
        wrap: true,
        mouse: MouseReport::Off,
        sgr_mouse: false,
        scroll_region: (0, rows - 1),
        rows,
    }
}

/// Runs `start()` and the attach replies for `windows` / `panes` rows,
/// returning the events and the capture commands the client asked for.
fn attach(c: &mut ControlClient, windows: &[&str], panes: &[String]) -> (Vec<ClientEvent>, String) {
    let start = String::from_utf8(c.start()).unwrap();
    assert_eq!(
        start,
        format!(
            "{}\n{}\n{}\n",
            set_window_size_latest(),
            list_windows(),
            list_panes()
        )
    );
    let mut lines: Vec<String> = vec![
        // tmux's own block for the attaching `new-session` (flags 0).
        "%begin 1 313 0".into(),
        "%end 1 313 0".into(),
        "%session-changed $0 xorp".into(),
        "%begin 1 314 1".into(),
        "%end 1 314 1".into(),
        "%begin 1 315 1".into(),
    ];
    lines.extend(windows.iter().map(|s| s.to_string()));
    lines.push("%end 1 315 1".into());
    lines.push("%begin 1 316 1".into());
    lines.extend(panes.iter().cloned());
    lines.push("%end 1 316 1".into());
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    feed(c, &refs)
}

#[test]
fn attach_builds_windows_and_emits_attached() {
    let mut c = ControlClient::new();
    let (events, cmds) = attach(
        &mut c,
        &[
            "@3 1 8205,80x24,0,0{40x24,0,0,1,39x24,41,0,2} 0 my  shell",
            "@0 0 b25d,80x24,0,0,0 1 bash",
        ],
        &[
            pane_row(0, 0, 2, 0, false, 24),
            pane_row(1, 3, 0, 0, false, 24),
            pane_row(2, 3, 0, 0, false, 24),
        ],
    );
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(
        cmds,
        format!(
            "{}\n{}\n{}\n",
            capture_pane(PaneId(0), false),
            capture_pane(PaneId(1), false),
            capture_pane(PaneId(2), false)
        )
    );
    let ws = c.windows();
    assert_eq!(ws.len(), 2);
    assert_eq!(
        (ws[0].id, ws[0].index, ws[0].name.as_str()),
        (WindowId(0), 0, "bash")
    );
    assert_eq!(
        (ws[1].id, ws[1].index, ws[1].name.as_str()),
        (WindowId(3), 1, "my  shell")
    );
    assert_eq!(c.window_of(PaneId(2)), Some(WindowId(3)));
    assert_eq!(c.window_of(PaneId(9)), None);

    let (events, _) = feed(
        &mut c,
        &[
            "%begin 1 317 1",
            "zero",
            "%end 1 317 1",
            "%begin 1 318 1",
            "one",
            "%end 1 318 1",
        ],
    );
    assert!(
        events.is_empty(),
        "Attached waits for every capture: {events:?}"
    );
    let (events, _) = feed(&mut c, &["%begin 1 319 1", "two", "%end 1 319 1"]);
    assert_eq!(events[0], ClientEvent::Attached);
    assert_eq!(events.len(), 4);
    let mut want = b"zero".to_vec();
    want.extend(mode_sequence(&modes(2, 0, false, 24)));
    assert_eq!(output_of(&events, 0), want);
    assert!(output_of(&events, 2).starts_with(b"two"));
}

#[test]
fn attach_fixture_block_is_skipped() {
    // attach.txt: tmux answers the attach itself with a flags-0 block, then
    // our command's reply comes with flags 1.
    let raw = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/attach.txt"
    ))
    .unwrap();
    let mut c = ControlClient::new();
    let (token, _) = c.send_with_reply("list-windows");
    let (events, _) = c.feed(&raw);
    assert!(events.contains(&ClientEvent::Reply {
        token,
        ok: true,
        lines: vec!["0: tmux* (1 panes) [80x24] [layout b25d,80x24,0,0,0] @0 (active)".into()],
    }));
    assert_eq!(events.last(), Some(&ClientEvent::Exit(None)));
}

#[test]
fn seed_drops_output_before_capture_and_keeps_output_after() {
    let mut c = ControlClient::new();
    let (_, cmds) = attach(
        &mut c,
        &["@0 0 b25d,80x24,0,0,0 1 bash"],
        &[pane_row(0, 0, 5, 3, false, 24)],
    );
    assert_eq!(cmds, format!("{}\n", capture_pane(PaneId(0), false)));
    let (events, _) = feed(
        &mut c,
        &[
            "%output %0 A",
            "%begin 1 317 1",
            "B",
            "%end 1 317 1",
            "%output %0 C",
        ],
    );
    let mut want = b"B".to_vec();
    want.extend(mode_sequence(&modes(5, 3, false, 24)));
    want.extend(b"C");
    assert_eq!(output_of(&events, 0), want);
    assert!(!output_of(&events, 0).contains(&b'A'));
}

#[test]
fn seed_holds_output_between_captures() {
    // Two panes: output for %0 after its capture but before %1's capture
    // finishes is held behind %0's seed.
    let mut c = ControlClient::new();
    attach(
        &mut c,
        &["@0 0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 1 bash"],
        &[
            pane_row(0, 0, 0, 0, false, 24),
            pane_row(1, 0, 0, 0, false, 24),
        ],
    );
    let (events, _) = feed(
        &mut c,
        &[
            "%begin 1 317 1",
            "x\ty\x1b[1mz",
            "",
            "%end 1 317 1",
            "%output %0 late",
            "%output %1 dropped",
            "%begin 1 318 1",
            "w",
            "%end 1 318 1",
        ],
    );
    assert_eq!(events[0], ClientEvent::Attached);
    let mut want = b"x\ty\x1b[1mz\r\n".to_vec();
    want.extend(mode_sequence(&modes(0, 0, false, 24)));
    want.extend(b"late");
    assert_eq!(output_of(&events, 0), want);
    assert!(!contains(&output_of(&events, 1), b"dropped"));
}

#[test]
fn alternate_screen_pane_seeds_both_screens() {
    let mut c = ControlClient::new();
    let (_, cmds) = attach(
        &mut c,
        &["@0 0 b25d,80x24,0,0,0 1 htop"],
        &[pane_row(0, 0, 1, 1, true, 24)],
    );
    // Normal screen (`-a` while the alternate screen is on) first.
    assert_eq!(
        cmds,
        format!(
            "{}\n{}\n",
            capture_pane(PaneId(0), true),
            capture_pane(PaneId(0), false)
        )
    );
    let (events, _) = feed(
        &mut c,
        &[
            "%output %0 before",
            "%begin 1 317 1",
            "normal1",
            "normal2",
            "%end 1 317 1",
            "%output %0 between",
            "%begin 1 318 1",
            "alt",
            "%end 1 318 1",
            "%output %0 after",
        ],
    );
    let mut want = b"normal1\r\nnormal2\x1b[m\x1b[?1049h\x1b[Halt".to_vec();
    want.extend(mode_sequence(&modes(1, 1, true, 24)));
    want.extend(b"betweenafter");
    assert_eq!(output_of(&events, 0), want);
}

#[test]
fn mode_sequence_sets_app_cursor_and_sgr_mouse() {
    let mut m = modes(4, 2, false, 24);
    m.app_cursor = true;
    m.mouse = MouseReport::Button;
    m.sgr_mouse = true;
    m.cursor_visible = false;
    let s = mode_sequence(&m);
    assert!(contains(&s, b"\x1b[?1h"));
    assert!(contains(&s, b"\x1b[?1002h"));
    assert!(contains(&s, b"\x1b[?1006h"));
    assert!(!contains(&s, b"r"), "full-screen region needs no DECSTBM");
    assert!(s.ends_with(b"\x1b[3;5H\x1b[?25l"));

    m.scroll_region = (2, 20);
    let s = mode_sequence(&m);
    assert!(contains(&s, b"\x1b[3;21r\x1b[3;5H"));
}

#[test]
fn reply_tokens_match_fifo() {
    let mut c = ControlClient::new();
    let (t1, b1) = c.send_with_reply("display -p one");
    let b2 = c.send("select-pane -t %0");
    let (t2, b3) = c.send_with_reply("bogus");
    assert_eq!(b1, b"display -p one\n");
    assert_eq!(b2, b"select-pane -t %0\n");
    assert_eq!(b3, b"bogus\n");
    assert_ne!(t1, t2);
    let (events, _) = feed(
        &mut c,
        &[
            "%begin 1 10 1",
            "one",
            "%end 1 10 1",
            "%begin 1 11 1",
            "%end 1 11 1",
            "%begin 1 12 1",
            "parse error: unknown command: bogus",
            "%error 1 12 1",
        ],
    );
    assert_eq!(
        events,
        vec![
            ClientEvent::Reply {
                token: t1,
                ok: true,
                lines: vec!["one".into()]
            },
            ClientEvent::Reply {
                token: t2,
                ok: false,
                lines: vec!["parse error: unknown command: bogus".into()]
            },
        ]
    );
}

#[test]
fn window_close_removes_window() {
    let mut c = ControlClient::new();
    attach(
        &mut c,
        &[
            "@0 0 b25d,80x24,0,0,0 1 bash",
            "@1 1 b25d,80x24,0,0,1 0 top",
        ],
        &[
            pane_row(0, 0, 0, 0, false, 24),
            pane_row(1, 1, 0, 0, false, 24),
        ],
    );
    feed(
        &mut c,
        &["%begin 1 1 1", "%end 1 1 1", "%begin 1 2 1", "%end 1 2 1"],
    );
    let (events, _) = feed(&mut c, &["%window-close @1", "%unlinked-window-close @7"]);
    assert_eq!(
        events,
        vec![
            ClientEvent::PaneClosed(PaneId(1)),
            ClientEvent::WindowClosed(WindowId(1))
        ]
    );
    assert_eq!(c.windows().len(), 1);
    assert_eq!(c.window_of(PaneId(1)), None);
    let (events, _) = feed(&mut c, &["%output %1 gone"]);
    assert!(events.is_empty());
}

#[test]
fn split_adds_and_seeds_new_pane() {
    let mut c = ControlClient::new();
    attach(
        &mut c,
        &["@0 0 b25d,80x24,0,0,0 1 bash"],
        &[pane_row(0, 0, 2, 0, false, 24)],
    );
    feed(&mut c, &["%begin 1 317 1", "$ ", "%end 1 317 1"]);
    // The split itself, as in split.txt.
    let (events, cmds) = feed(
        &mut c,
        &[
            "%window-pane-changed @0 %1",
            "%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *",
            "%output %0 \\015\\033[K$ ",
            "%output %1 \\033[?1034h$ ",
        ],
    );
    assert_eq!(cmds, format!("{}\n", list_panes()));
    assert_eq!(events[0], ClientEvent::LayoutChanged(WindowId(0)));
    assert_eq!(output_of(&events, 0), b"\r\x1b[K$ ");
    assert!(output_of(&events, 1).is_empty());
    assert_eq!(c.window_of(PaneId(1)), Some(WindowId(0)));

    let (events, cmds) = feed(
        &mut c,
        &[
            "%begin 1 318 1",
            &pane_row(0, 0, 2, 0, false, 24),
            &pane_row(1, 0, 2, 0, false, 24),
            "%end 1 318 1",
        ],
    );
    assert!(events.is_empty());
    assert_eq!(cmds, format!("{}\n", capture_pane(PaneId(1), false)));
    let (events, _) = feed(
        &mut c,
        &["%begin 1 319 1", "$ ", "%end 1 319 1", "%output %1 x"],
    );
    let mut want = b"$ ".to_vec();
    want.extend(mode_sequence(&modes(2, 0, false, 24)));
    want.extend(b"x");
    assert_eq!(output_of(&events, 1), want);

    // Closing the new pane.
    let (events, _) = feed(
        &mut c,
        &["%layout-change @0 b25d,80x24,0,0,0 b25d,80x24,0,0,0 *"],
    );
    assert_eq!(
        events,
        vec![
            ClientEvent::LayoutChanged(WindowId(0)),
            ClientEvent::PaneClosed(PaneId(1))
        ]
    );
}

#[test]
fn new_window_is_listed_and_seeded() {
    let mut c = ControlClient::new();
    attach(
        &mut c,
        &["@0 0 b25d,80x24,0,0,0 1 bash"],
        &[pane_row(0, 0, 0, 0, false, 24)],
    );
    feed(&mut c, &["%begin 1 317 1", "%end 1 317 1"]);
    let (events, cmds) = feed(&mut c, &["%window-add @1", "%unlinked-window-add @9"]);
    assert!(events.is_empty());
    assert_eq!(cmds, format!("{}\n{}\n", list_windows(), list_panes()));
    let (events, cmds) = feed(
        &mut c,
        &[
            "%begin 1 318 1",
            "@0 0 b25d,80x24,0,0,0 0 bash",
            "@1 1 b25d,80x24,0,0,1 1 tmux",
            "%end 1 318 1",
            "%window-renamed @1 my  shell",
            "%begin 1 319 1",
            &pane_row(0, 0, 0, 0, false, 24),
            &pane_row(1, 1, 0, 0, false, 24),
            "%end 1 319 1",
        ],
    );
    assert_eq!(
        events,
        vec![
            ClientEvent::WindowAdded(WindowId(1)),
            ClientEvent::WindowRenamed(WindowId(1))
        ]
    );
    assert_eq!(c.windows()[1].name, "my  shell");
    assert_eq!(cmds, format!("{}\n", capture_pane(PaneId(1), false)));
}

#[test]
fn exit_reports_reason() {
    let mut c = ControlClient::new();
    let (events, _) = feed(&mut c, &["%exit server exited"]);
    assert_eq!(
        events,
        vec![ClientEvent::Exit(Some("server exited".into()))]
    );
    let mut c = ControlClient::new();
    let raw = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/exit.txt"
    ))
    .unwrap();
    let (events, _) = c.feed(&raw);
    assert_eq!(events, vec![ClientEvent::Exit(None)]);
}

#[test]
fn output_for_unknown_pane_is_ignored() {
    let mut c = ControlClient::new();
    attach(
        &mut c,
        &["@0 0 b25d,80x24,0,0,0 1 bash"],
        &[pane_row(0, 0, 0, 0, false, 24)],
    );
    feed(&mut c, &["%begin 1 317 1", "%end 1 317 1"]);
    let (events, cmds) = feed(&mut c, &["%output %42 hello", "%output %0 hi"]);
    assert_eq!(
        events,
        vec![ClientEvent::PaneOutput {
            pane: PaneId(0),
            data: b"hi".to_vec()
        }]
    );
    assert!(cmds.is_empty());
}

#[test]
fn garbage_never_panics() {
    let mut c = ControlClient::new();
    c.start();
    let junk: &[&[u8]] = &[
        b"%begin\n%end x y z\n%begin 1 2 1\n%begin 1 3 1\n\xff\xfe\n%end 1 2 1\n",
        b"%end 1 9 1\n%error 1 9 1\n%layout-change @0 nonsense x *\n%layout-change\n",
        b"%output\n%output %\n%output %99999999999 x\n%window-close @0\n%window-add @\n",
        b"%begin 1 4 1\n@0 zero bad\n@1 1 b25d,0x0,0,0,1 1\n%end 1 4 1\n",
        b"%begin 1 5 1\n%0 @0 1\n%1 @1 a b c d e f g h i j k l m n\n%end 1 5 1\n",
        b"%begin 1 6 1\n%1 @1 0 0 1 1 1 1 1 1 1 1 1 1 9 3\n%end 1 6 1\n",
        b"%window-renamed\n%window-renamed @5 x\n%exit\n\n\r\n%%%\n",
        b"%begin 1 7 1\n%end 1 7 1\n%begin 1 8 1\n%end 1 8 1\n",
    ];
    for j in junk {
        let _ = c.feed(j);
    }
    for b in 0..=255u8 {
        let _ = c.feed(&[b, b'\n', b'%', b]);
    }
    // A block that never closes swallows everything after it as body.
    let _ = c.feed(b"\n%begin 1 9 1\n%output %0 x\n%exit\n");
}
