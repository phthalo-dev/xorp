use xorp_terminal::{
    GridPoint, Key, Mods, MouseAction, MouseButton, MouseMode, TermMode, encode_key, encode_mouse,
    encode_paste,
};

fn mode() -> TermMode {
    TermMode {
        app_cursor: false,
        bracketed_paste: false,
        mouse_reporting: MouseMode::Off,
        sgr_mouse: false,
        alt_screen: false,
    }
}

const NONE: Mods = Mods {
    ctrl: false,
    alt: false,
    shift: false,
};
const CTRL: Mods = Mods {
    ctrl: true,
    alt: false,
    shift: false,
};
const ALT: Mods = Mods {
    ctrl: false,
    alt: true,
    shift: false,
};
const SHIFT: Mods = Mods {
    ctrl: false,
    alt: false,
    shift: true,
};

fn key(k: Key, m: Mods) -> Vec<u8> {
    encode_key(k, m, &mode()).unwrap()
}

#[test]
fn simple_keys() {
    assert_eq!(key(Key::Enter, NONE), b"\r");
    assert_eq!(key(Key::Backspace, NONE), b"\x7f");
    assert_eq!(key(Key::Tab, NONE), b"\t");
    assert_eq!(key(Key::Tab, SHIFT), b"\x1b[Z");
    assert_eq!(key(Key::Escape, NONE), b"\x1b");
    assert_eq!(key(Key::Char('a'), NONE), b"a");
    assert_eq!(key(Key::Char('A'), SHIFT), b"A");
    assert_eq!(key(Key::Char('é'), NONE), "é".as_bytes());
}

#[test]
fn ctrl_and_alt_chars() {
    assert_eq!(key(Key::Char('c'), CTRL), b"\x03");
    assert_eq!(key(Key::Char('C'), CTRL), b"\x03");
    assert_eq!(key(Key::Char('['), CTRL), b"\x1b");
    assert_eq!(key(Key::Char(' '), CTRL), b"\x00");
    assert_eq!(key(Key::Char('b'), ALT), b"\x1bb");
    let both = Mods {
        ctrl: true,
        alt: true,
        shift: false,
    };
    assert_eq!(key(Key::Char('c'), both), b"\x1b\x03");
}

#[test]
fn cursor_keys() {
    assert_eq!(key(Key::Up, NONE), b"\x1b[A");
    let app = TermMode {
        app_cursor: true,
        ..mode()
    };
    assert_eq!(encode_key(Key::Up, NONE, &app).unwrap(), b"\x1bOA");
    assert_eq!(key(Key::Left, CTRL), b"\x1b[1;5D");
    assert_eq!(key(Key::Right, ALT), b"\x1b[1;3C");
    assert_eq!(key(Key::Home, NONE), b"\x1b[H");
    assert_eq!(key(Key::End, NONE), b"\x1b[F");
    assert_eq!(encode_key(Key::Home, NONE, &app).unwrap(), b"\x1bOH");
    assert_eq!(encode_key(Key::End, NONE, &app).unwrap(), b"\x1bOF");
    assert_eq!(key(Key::End, SHIFT), b"\x1b[1;2F");
}

#[test]
fn tilde_and_function_keys() {
    assert_eq!(key(Key::Delete, NONE), b"\x1b[3~");
    assert_eq!(key(Key::PageUp, NONE), b"\x1b[5~");
    assert_eq!(key(Key::PageDown, NONE), b"\x1b[6~");
    assert_eq!(key(Key::Insert, NONE), b"\x1b[2~");
    assert_eq!(key(Key::Delete, CTRL), b"\x1b[3;5~");
    assert_eq!(key(Key::F(1), NONE), b"\x1bOP");
    assert_eq!(key(Key::F(4), NONE), b"\x1bOS");
    assert_eq!(key(Key::F(1), SHIFT), b"\x1b[1;2P");
    assert_eq!(key(Key::F(5), NONE), b"\x1b[15~");
    assert_eq!(key(Key::F(12), NONE), b"\x1b[24~");
    assert_eq!(key(Key::F(5), CTRL), b"\x1b[15;5~");
    assert_eq!(encode_key(Key::F(0), NONE, &mode()), None);
    assert_eq!(encode_key(Key::F(13), NONE, &mode()), None);
}

#[test]
fn paste() {
    assert_eq!(encode_paste("a\nb", &mode()), b"a\rb");
    assert_eq!(encode_paste("a\r\nb", &mode()), b"a\rb");
    let bp = TermMode {
        bracketed_paste: true,
        ..mode()
    };
    assert_eq!(encode_paste("a\nb", &bp), b"\x1b[200~a\nb\x1b[201~");
    assert_eq!(encode_paste("x\x1b[201~y", &bp), b"\x1b[200~xy\x1b[201~");
}

fn mm(reporting: MouseMode, sgr: bool) -> TermMode {
    TermMode {
        mouse_reporting: reporting,
        sgr_mouse: sgr,
        ..mode()
    }
}

const AT: GridPoint = GridPoint { col: 4, row: 2 };

#[test]
fn mouse_sgr() {
    let m = mm(MouseMode::Click, true);
    let e = |b, a| encode_mouse(b, a, AT, NONE, &m);
    assert_eq!(
        e(MouseButton::Left, MouseAction::Press).unwrap(),
        b"\x1b[<0;5;3M"
    );
    assert_eq!(
        e(MouseButton::Left, MouseAction::Release).unwrap(),
        b"\x1b[<0;5;3m"
    );
    assert_eq!(
        e(MouseButton::Right, MouseAction::Press).unwrap(),
        b"\x1b[<2;5;3M"
    );
    assert_eq!(
        e(MouseButton::WheelUp, MouseAction::Press).unwrap(),
        b"\x1b[<64;5;3M"
    );
    assert_eq!(
        e(MouseButton::WheelDown, MouseAction::Press).unwrap(),
        b"\x1b[<65;5;3M"
    );
    assert_eq!(e(MouseButton::Left, MouseAction::Drag), None);
}

#[test]
fn mouse_drag_and_mods() {
    let m = mm(MouseMode::Drag, true);
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Drag, AT, NONE, &m).unwrap(),
        b"\x1b[<32;5;3M"
    );
    let all = Mods {
        ctrl: true,
        alt: true,
        shift: true,
    };
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Press, AT, all, &m).unwrap(),
        b"\x1b[<28;5;3M"
    );
    let neg = GridPoint { col: 0, row: -3 };
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Press, neg, NONE, &m).unwrap(),
        b"\x1b[<0;1;1M"
    );
}

#[test]
fn mouse_legacy() {
    let m = mm(MouseMode::Click, false);
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Press, AT, NONE, &m).unwrap(),
        [0x1b, b'[', b'M', 32, 32 + 5, 32 + 3]
    );
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Release, AT, NONE, &m).unwrap(),
        [0x1b, b'[', b'M', 35, 32 + 5, 32 + 3]
    );
    let far = GridPoint { col: 223, row: 0 };
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Press, far, NONE, &m),
        None
    );
    let edge = GridPoint { col: 222, row: 0 };
    assert!(encode_mouse(MouseButton::Left, MouseAction::Press, edge, NONE, &m).is_some());
}

#[test]
fn mouse_off() {
    let m = mm(MouseMode::Off, true);
    assert_eq!(
        encode_mouse(MouseButton::Left, MouseAction::Press, AT, NONE, &m),
        None
    );
}

#[test]
fn bracketed_paste_strips_nested_end_marker() {
    let bp = TermMode {
        bracketed_paste: true,
        ..mode()
    };
    assert_eq!(
        encode_paste("a\x1b[20\x1b[201~1~b", &bp),
        b"\x1b[200~ab\x1b[201~"
    );
}
