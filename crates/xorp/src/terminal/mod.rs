//! The terminal view: GPUI element, layout helpers, input decisions, the
//! interactive `TerminalPane` and where its input goes (`PaneIo`).

mod element;
mod find_bar;
mod input;
mod io;
mod layout;
mod pane;
pub(crate) mod pump;

pub use element::{TerminalElement, cell_metrics};
pub use io::{PaneIo, TmuxSink};
pub use layout::{CellMetrics, StyledRun, layout_row, point_to_cell, size_for_bounds};
pub use pane::{INITIAL_SIZE, PaneEvent, TerminalPane};
