//! tmux control-mode client pieces for Xorp. No GPUI, tokio or SSH here: bytes
//! in, events out, command strings out.

pub mod client;
pub mod command;
pub mod layout;
pub mod protocol;
pub mod seed;

pub use client::{ClientEvent, ControlClient, Window};
pub use command::{
    Axis, SEND_KEYS_CHUNK, capture_pane, kill_pane, kill_window, list_panes, list_windows,
    new_window, pane_modes, quote, refresh_client_size, resize_pane, select_pane, send_keys,
    set_window_size_latest, split_window,
};
pub use layout::{Divider, LayoutError, LayoutNode, Rect, ResizeTarget, parse_layout};

pub use protocol::{
    Line, LineSplitter, Notification, PaneId, ParseError, SessionId, WindowId, parse_line,
    parse_line_in, parse_notification, unescape_output,
};
pub use seed::{MouseReport, PaneModes, mode_sequence};
