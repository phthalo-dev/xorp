//! tmux control-mode wire format: line splitting, `%begin`/`%end` blocks,
//! `%`-notifications and `%output` unescaping.
//!
//! Everything here is pure: bytes in, typed lines out.

use std::fmt;

/// A pane id, written `%N` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PaneId(pub u32);

/// A window id, written `@N` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(pub u32);

/// A session id, written `$N` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(pub u32);

impl fmt::Display for PaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%{}", self.0)
    }
}

impl fmt::Display for WindowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}", self.0)
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${}", self.0)
    }
}

/// One classified control-mode line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Begin {
        time: u64,
        number: u64,
        flags: u32,
    },
    End {
        time: u64,
        number: u64,
        flags: u32,
    },
    Error {
        time: u64,
        number: u64,
        flags: u32,
    },
    Notification(Notification),
    /// A line inside a %begin/%end block.
    Body(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    Output {
        pane: PaneId,
        data: Vec<u8>,
    },
    WindowAdd(WindowId),
    UnlinkedWindowAdd(WindowId),
    WindowClose(WindowId),
    UnlinkedWindowClose(WindowId),
    WindowRenamed {
        window: WindowId,
        name: String,
    },
    LayoutChange {
        window: WindowId,
        layout: String,
        visible_layout: String,
        flags: String,
    },
    WindowPaneChanged {
        window: WindowId,
        pane: PaneId,
    },
    SessionChanged {
        session: SessionId,
        name: String,
    },
    SessionWindowChanged {
        session: SessionId,
        window: WindowId,
    },
    SessionsChanged,
    PaneModeChanged(PaneId),
    Exit(Option<String>),
    /// Anything else starting with `%`, kept verbatim.
    Other(String),
}

/// Why a `%` line could not be parsed as a known notification.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("malformed {0} line")]
    Malformed(&'static str),
}

/// Splits a byte stream into lines at `\n`, stripping a trailing `\r`.
/// A partial trailing line stays buffered until its newline arrives.
#[derive(Debug, Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(pos) = self.buf[start..].iter().position(|&b| b == b'\n') {
            let end = start + pos;
            let mut line = self.buf[start..end].to_vec();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            lines.push(line);
            start = end + 1;
        }
        self.buf.drain(..start);
        lines
    }
}

/// Decodes `%output` payload escapes: `\ooo` (three octal digits) becomes that
/// byte; every other byte, including UTF-8 continuation bytes, is literal.
pub fn unescape_output(escaped: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(escaped.len());
    let mut i = 0;
    while i < escaped.len() {
        let b = escaped[i];
        if b == b'\\'
            && i + 3 < escaped.len()
            && escaped[i + 1..i + 4]
                .iter()
                .all(|d| (b'0'..=b'7').contains(d))
        {
            let v = (u32::from(escaped[i + 1] - b'0') << 6)
                | (u32::from(escaped[i + 2] - b'0') << 3)
                | u32::from(escaped[i + 3] - b'0');
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

/// Classifies one line. `in_block` is true between `%begin` and its
/// `%end`/`%error`; inside a block everything except `%end`/`%error` is `Body`.
pub fn parse_line(line: &[u8], in_block: bool) -> Line {
    parse_line_in(line, in_block.then_some(None))
}

/// Like [`parse_line`], but `block` carries the open block's command number:
/// `None` means no block is open, `Some(None)` means a block is open and any
/// `%end`/`%error` closes it, and `Some(Some(n))` closes only on number `n`.
pub fn parse_line_in(line: &[u8], block: Option<Option<u64>>) -> Line {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let body = || Line::Body(String::from_utf8_lossy(line).into_owned());
    if !line.starts_with(b"%") {
        return body();
    }
    let text = String::from_utf8_lossy(line);
    let (word, rest) = match text.split_once(' ') {
        Some((w, r)) => (w, r),
        None => (&*text, ""),
    };
    match (word, block) {
        ("%begin", None) => {
            if let Some((time, number, flags)) = guard_numbers(rest) {
                return Line::Begin {
                    time,
                    number,
                    flags,
                };
            }
        }
        ("%end" | "%error", Some(open)) => {
            if let Some((time, number, flags)) = guard_numbers(rest)
                && open.is_none_or(|n| n == number)
            {
                return if word == "%end" {
                    Line::End {
                        time,
                        number,
                        flags,
                    }
                } else {
                    Line::Error {
                        time,
                        number,
                        flags,
                    }
                };
            }
            return body();
        }
        _ => {}
    }
    if block.is_some() {
        return body();
    }
    match parse_notification(line) {
        Ok(n) => Line::Notification(n),
        Err(_) => Line::Notification(Notification::Other(text.into_owned())),
    }
}

fn guard_numbers(rest: &str) -> Option<(u64, u64, u32)> {
    let mut it = rest.split(' ');
    let time = it.next()?.parse().ok()?;
    let number = it.next()?.parse().ok()?;
    let flags = it.next()?.parse().ok()?;
    Some((time, number, flags))
}

fn id(s: &str, sigil: char) -> Option<u32> {
    s.strip_prefix(sigil)?.parse().ok()
}

/// Parses a `%` notification line. Unknown names come back as
/// `Notification::Other`; a known name with bad fields is an error.
pub fn parse_notification(line: &[u8]) -> Result<Notification, ParseError> {
    // `%output` carries raw (non-UTF-8-safe) bytes, so it is handled on bytes.
    if let Some(rest) = line.strip_prefix(b"%output ") {
        let bad = || ParseError::Malformed("%output");
        let sp = rest.iter().position(|&b| b == b' ').unwrap_or(rest.len());
        let pane = std::str::from_utf8(&rest[..sp]).map_err(|_| bad())?;
        let pane = id(pane, '%').ok_or_else(bad)?;
        let data = rest.get(sp + 1..).unwrap_or(&[]);
        return Ok(Notification::Output {
            pane: PaneId(pane),
            data: unescape_output(data),
        });
    }
    let text = String::from_utf8_lossy(line);
    let (word, rest) = match text.split_once(' ') {
        Some((w, r)) => (w, r),
        None => (&*text, ""),
    };
    let other = || Notification::Other(text.to_string());
    let win = |name: &'static str| {
        id(rest, '@')
            .map(WindowId)
            .ok_or(ParseError::Malformed(name))
    };
    Ok(match word {
        "%window-add" => Notification::WindowAdd(win("%window-add")?),
        "%unlinked-window-add" => Notification::UnlinkedWindowAdd(win("%unlinked-window-add")?),
        "%window-close" => Notification::WindowClose(win("%window-close")?),
        "%unlinked-window-close" => {
            Notification::UnlinkedWindowClose(win("%unlinked-window-close")?)
        }
        "%window-renamed" => {
            let bad = ParseError::Malformed("%window-renamed");
            let (w, name) = rest.split_once(' ').ok_or(bad.clone())?;
            let window = id(w, '@').ok_or(bad)?;
            Notification::WindowRenamed {
                window: WindowId(window),
                name: name.to_string(),
            }
        }
        "%layout-change" => {
            let bad = ParseError::Malformed("%layout-change");
            let mut it = rest.splitn(4, ' ');
            let window = id(it.next().unwrap_or(""), '@').ok_or(bad.clone())?;
            let layout = it.next().ok_or(bad.clone())?;
            let visible = it.next().ok_or(bad)?;
            Notification::LayoutChange {
                window: WindowId(window),
                layout: layout.to_string(),
                visible_layout: visible.to_string(),
                flags: it.next().unwrap_or("").to_string(),
            }
        }
        "%window-pane-changed" => {
            let bad = ParseError::Malformed("%window-pane-changed");
            let (w, p) = rest.split_once(' ').ok_or(bad.clone())?;
            Notification::WindowPaneChanged {
                window: WindowId(id(w, '@').ok_or(bad.clone())?),
                pane: PaneId(id(p, '%').ok_or(bad)?),
            }
        }
        "%session-changed" => {
            let bad = ParseError::Malformed("%session-changed");
            let (s, name) = rest.split_once(' ').ok_or(bad.clone())?;
            Notification::SessionChanged {
                session: SessionId(id(s, '$').ok_or(bad)?),
                name: name.to_string(),
            }
        }
        "%session-window-changed" => {
            let bad = ParseError::Malformed("%session-window-changed");
            let (s, w) = rest.split_once(' ').ok_or(bad.clone())?;
            Notification::SessionWindowChanged {
                session: SessionId(id(s, '$').ok_or(bad.clone())?),
                window: WindowId(id(w, '@').ok_or(bad)?),
            }
        }
        "%sessions-changed" => Notification::SessionsChanged,
        "%pane-mode-changed" => Notification::PaneModeChanged(PaneId(
            id(rest, '%').ok_or(ParseError::Malformed("%pane-mode-changed"))?,
        )),
        "%exit" => Notification::Exit((!rest.is_empty()).then(|| rest.to_string())),
        _ => other(),
    })
}
