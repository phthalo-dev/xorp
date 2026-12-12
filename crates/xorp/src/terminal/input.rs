//! Pure input decisions for `TerminalPane`: which keystrokes are encoded,
//! and where mouse clicks and wheel events go. No GPUI state, so unit-tested.

use gpui::{Keystroke, Modifiers};
use xorp_terminal::{Key, Mods, MouseMode, TermMode};

/// Terminal modifiers for a GPUI modifier state. ⌘ is dropped (it never
/// reaches the remote side) and Option is Meta.
pub fn term_mods(m: &Modifiers) -> Mods {
    Mods {
        ctrl: m.control,
        alt: m.alt,
        shift: m.shift,
    }
}

/// The key to encode for `ks`, or `None` when the keystroke is not ours:
/// anything with ⌘ (left to actions), and plain or shifted printable keys,
/// which arrive as text through the input handler so IME and dead keys work.
pub fn map_keystroke(ks: &Keystroke) -> Option<(Key, Mods)> {
    let m = &ks.modifiers;
    if m.platform {
        return None;
    }
    let mods = term_mods(m);
    let key = match ks.key.as_str() {
        "enter" => Key::Enter,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "escape" => Key::Escape,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        "space" => Key::Char(' '),
        name => match function_key(name) {
            Some(n) => Key::F(n),
            None => {
                let mut chars = name.chars();
                let (Some(c), None) = (chars.next(), chars.next()) else {
                    return None;
                };
                // GPUI reports shift-a as key "a" + shift; other shifted
                // symbols arrive already shifted with shift cleared.
                Key::Char(if m.shift { c.to_ascii_uppercase() } else { c })
            }
        },
    };
    if matches!(key, Key::Char(_)) && !mods.ctrl && !mods.alt {
        return None;
    }
    Some((key, mods))
}

fn function_key(name: &str) -> Option<u8> {
    let n: u8 = name.strip_prefix('f')?.parse().ok()?;
    (1..=12).contains(&n).then_some(n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseRoute {
    /// Select text locally.
    Select,
    /// Report the event to the remote application.
    Report,
}

/// Mouse events go to the remote side only when it asked for them, the
/// viewport is on the live screen, and Shift is not held (Shift forces a
/// local selection, as in other terminals).
pub fn mouse_route(mode: &TermMode, shift: bool, display_offset: usize) -> MouseRoute {
    if mode.mouse_reporting != MouseMode::Off && !shift && display_offset == 0 {
        MouseRoute::Report
    } else {
        MouseRoute::Select
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelRoute {
    /// Scroll the local scrollback.
    Scrollback,
    /// Report wheel buttons to the remote application.
    Report,
    /// Send Up/Down keys, so pagers on the alternate screen scroll.
    ArrowKeys,
}

pub fn wheel_route(mode: &TermMode, shift: bool, display_offset: usize) -> WheelRoute {
    match mouse_route(mode, shift, display_offset) {
        MouseRoute::Report => WheelRoute::Report,
        MouseRoute::Select if mode.alt_screen => WheelRoute::ArrowKeys,
        MouseRoute::Select => WheelRoute::Scrollback,
    }
}

/// Whole lines to scroll for a wheel delta in pixels (positive = up, into
/// history), carrying the remainder in `accum` so trackpads scroll smoothly.
/// A change of direction drops the old remainder.
pub fn wheel_lines(accum: &mut f32, delta_px: f32, line_height: f32) -> i32 {
    if line_height <= 0. || !delta_px.is_finite() {
        return 0;
    }
    if accum.signum() != delta_px.signum() {
        *accum = 0.;
    }
    *accum += delta_px;
    let lines = (*accum / line_height).trunc();
    *accum -= lines * line_height;
    lines as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ks(key: &str, f: impl FnOnce(&mut Modifiers)) -> Keystroke {
        let mut modifiers = Modifiers::default();
        f(&mut modifiers);
        Keystroke {
            modifiers,
            key: key.into(),
            key_char: None,
        }
    }

    fn none(_: &mut Modifiers) {}

    fn mode(reporting: MouseMode, alt_screen: bool) -> TermMode {
        TermMode {
            app_cursor: false,
            bracketed_paste: false,
            mouse_reporting: reporting,
            sgr_mouse: true,
            alt_screen,
        }
    }

    #[test]
    fn cmd_is_never_encoded() {
        assert_eq!(map_keystroke(&ks("c", |m| m.platform = true)), None);
        assert_eq!(map_keystroke(&ks("up", |m| m.platform = true)), None);
        let cmd_ctrl = ks("a", |m| {
            m.platform = true;
            m.control = true;
        });
        assert_eq!(map_keystroke(&cmd_ctrl), None);
    }

    #[test]
    fn plain_text_goes_to_input_handler() {
        assert_eq!(map_keystroke(&ks("a", none)), None);
        assert_eq!(map_keystroke(&ks("a", |m| m.shift = true)), None);
        assert_eq!(map_keystroke(&ks("space", none)), None);
        assert_eq!(map_keystroke(&ks("!", none)), None);
    }

    #[test]
    fn ctrl_and_option_chars_are_encoded() {
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        assert_eq!(
            map_keystroke(&ks("c", |m| m.control = true)),
            Some((Key::Char('c'), ctrl))
        );
        assert_eq!(
            map_keystroke(&ks("space", |m| m.control = true)),
            Some((Key::Char(' '), ctrl))
        );
        let meta_shift = Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        };
        assert_eq!(
            map_keystroke(&ks("b", |m| {
                m.alt = true;
                m.shift = true;
            })),
            Some((Key::Char('B'), meta_shift))
        );
    }

    #[test]
    fn named_keys_map() {
        let plain = Mods::default();
        assert_eq!(map_keystroke(&ks("enter", none)), Some((Key::Enter, plain)));
        assert_eq!(
            map_keystroke(&ks("backspace", none)),
            Some((Key::Backspace, plain))
        );
        assert_eq!(
            map_keystroke(&ks("escape", none)),
            Some((Key::Escape, plain))
        );
        assert_eq!(map_keystroke(&ks("up", none)), Some((Key::Up, plain)));
        assert_eq!(
            map_keystroke(&ks("pagedown", none)),
            Some((Key::PageDown, plain))
        );
        assert_eq!(map_keystroke(&ks("f5", none)), Some((Key::F(5), plain)));
        assert_eq!(map_keystroke(&ks("f13", none)), None);
        let shift = Mods {
            shift: true,
            ..plain
        };
        assert_eq!(
            map_keystroke(&ks("tab", |m| m.shift = true)),
            Some((Key::Tab, shift))
        );
    }

    #[test]
    fn mouse_selects_unless_remote_wants_it() {
        let off = mode(MouseMode::Off, false);
        let on = mode(MouseMode::Drag, false);
        assert_eq!(mouse_route(&off, false, 0), MouseRoute::Select);
        assert_eq!(mouse_route(&on, false, 0), MouseRoute::Report);
        assert_eq!(mouse_route(&on, true, 0), MouseRoute::Select);
        assert_eq!(mouse_route(&on, false, 3), MouseRoute::Select);
    }

    #[test]
    fn wheel_routes() {
        let normal = mode(MouseMode::Off, false);
        let pager = mode(MouseMode::Off, true);
        let htop = mode(MouseMode::Click, true);
        assert_eq!(wheel_route(&normal, false, 0), WheelRoute::Scrollback);
        assert_eq!(wheel_route(&pager, false, 0), WheelRoute::ArrowKeys);
        assert_eq!(wheel_route(&htop, false, 0), WheelRoute::Report);
        assert_eq!(wheel_route(&htop, true, 0), WheelRoute::ArrowKeys);
        let shell_with_mouse = mode(MouseMode::Click, false);
        assert_eq!(
            wheel_route(&shell_with_mouse, true, 0),
            WheelRoute::Scrollback
        );
    }

    #[test]
    fn wheel_lines_accumulate_pixels() {
        let mut acc = 0.;
        assert_eq!(wheel_lines(&mut acc, 10., 16.), 0);
        assert_eq!(wheel_lines(&mut acc, 10., 16.), 1);
        assert!((acc - 4.).abs() < 1e-4);
        assert_eq!(wheel_lines(&mut acc, -40., 16.), -2);
        assert!((acc + 8.).abs() < 1e-4);
        assert_eq!(wheel_lines(&mut acc, 48., 16.), 3);
        assert_eq!(wheel_lines(&mut acc, 5., 0.), 0);
    }
}
