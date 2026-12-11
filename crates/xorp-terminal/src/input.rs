//! Encodes keys, pastes and mouse events into the bytes sent to the remote shell.

use crate::model::{MouseMode, TermMode};
use crate::selection::GridPoint;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

/// Modifier state. Cmd never reaches this layer; Option is treated as Meta.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    fn any(self) -> bool {
        self.ctrl || self.alt || self.shift
    }

    /// xterm modifier parameter: 1 + shift(1) + alt(2) + ctrl(4).
    fn param(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }
}

fn csi_final(final_byte: char, mods: Mods) -> Vec<u8> {
    format!("\x1b[1;{}{}", mods.param(), final_byte).into_bytes()
}

fn csi_tilde(code: u8, mods: Mods) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[{};{}~", code, mods.param()).into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn ctrl_char(c: char) -> Option<u8> {
    match c {
        ' ' | '@' => Some(0x00),
        'a'..='z' | 'A'..='Z' => Some(c as u8 & 0x1f),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

pub fn encode_key(key: Key, mods: Mods, mode: &TermMode) -> Option<Vec<u8>> {
    let with_meta = |mut bytes: Vec<u8>| {
        if mods.alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };
    let cursor = |final_byte: char| {
        if mods.any() {
            csi_final(final_byte, mods)
        } else if mode.app_cursor {
            format!("\x1bO{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    Some(match key {
        Key::Char(c) => {
            let bytes = match mods.ctrl.then(|| ctrl_char(c)).flatten() {
                Some(b) => vec![b],
                None => c.to_string().into_bytes(),
            };
            with_meta(bytes)
        }
        Key::Enter => with_meta(vec![b'\r']),
        Key::Backspace => with_meta(vec![0x7f]),
        Key::Escape => with_meta(vec![0x1b]),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => with_meta(vec![b'\t']),
        Key::Up => cursor('A'),
        Key::Down => cursor('B'),
        Key::Right => cursor('C'),
        Key::Left => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert => csi_tilde(2, mods),
        Key::Delete => csi_tilde(3, mods),
        Key::PageUp => csi_tilde(5, mods),
        Key::PageDown => csi_tilde(6, mods),
        Key::F(n @ 1..=4) => {
            let f = ['P', 'Q', 'R', 'S'][usize::from(n) - 1];
            if mods.any() {
                csi_final(f, mods)
            } else {
                format!("\x1bO{f}").into_bytes()
            }
        }
        Key::F(n) => {
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                12 => 24,
                _ => return None,
            };
            csi_tilde(code, mods)
        }
    })
}

pub fn encode_paste(text: &str, mode: &TermMode) -> Vec<u8> {
    if mode.bracketed_paste {
        // Strip until stable: removing one marker can splice a new one together.
        let mut clean = text.to_string();
        while clean.contains("\x1b[201~") {
            clean = clean.replace("\x1b[201~", "");
        }
        let mut out = b"\x1b[200~".to_vec();
        out.extend_from_slice(clean.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Drag,
}

pub fn encode_mouse(
    btn: MouseButton,
    action: MouseAction,
    at: GridPoint,
    mods: Mods,
    mode: &TermMode,
) -> Option<Vec<u8>> {
    match (mode.mouse_reporting, action) {
        (MouseMode::Off, _) => return None,
        (MouseMode::Click, MouseAction::Drag) => return None,
        _ => {}
    }
    let wheel = matches!(btn, MouseButton::WheelUp | MouseButton::WheelDown);
    if wheel && action != MouseAction::Press {
        return None;
    }
    let base: u32 = match btn {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    let mod_bits = 4 * u32::from(mods.shift) + 8 * u32::from(mods.alt) + 16 * u32::from(mods.ctrl);
    let col = u32::from(at.col) + 1;
    let row = at.row.max(0) as u32 + 1;

    if mode.sgr_mouse {
        let code = base + mod_bits + if action == MouseAction::Drag { 32 } else { 0 };
        let end = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        Some(format!("\x1b[<{code};{col};{row}{end}").into_bytes())
    } else {
        let code = match action {
            MouseAction::Release => 3 + mod_bits,
            MouseAction::Press => base + mod_bits,
            MouseAction::Drag => base + mod_bits + 32,
        };
        if col > 223 || row > 223 {
            return None;
        }
        Some(vec![
            0x1b,
            b'[',
            b'M',
            (32 + code) as u8,
            (32 + col) as u8,
            (32 + row) as u8,
        ])
    }
}
