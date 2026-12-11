//! Pure terminal emulation layer over `alacritty_terminal`. No GPUI, no I/O.

mod input;
mod links;
mod model;
mod search;
mod selection;
mod snapshot;

pub use input::{Key, Mods, MouseAction, MouseButton, encode_key, encode_mouse, encode_paste};
pub use links::url_at;
pub use model::{MouseMode, TermEvent, TermMode, TermSize, TerminalModel};
pub use search::SearchMatch;
pub use selection::{GridPoint, SelectionKind};
pub use snapshot::{CellFlags, GridSnapshot, SnapshotCell, TermColor};
