//! Pure terminal emulation layer over `alacritty_terminal`. No GPUI, no I/O.

mod model;
mod snapshot;

pub use model::{MouseMode, TermEvent, TermMode, TermSize, TerminalModel};
pub use snapshot::{CellFlags, GridSnapshot, SnapshotCell, TermColor};
