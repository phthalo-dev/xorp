//! tmux control-mode client pieces for Xorp. No GPUI, tokio or SSH here: bytes
//! in, events out, command strings out.

pub mod protocol;

pub use protocol::{
    Line, LineSplitter, Notification, PaneId, ParseError, SessionId, WindowId, parse_line,
    parse_line_in, parse_notification, unescape_output,
};
