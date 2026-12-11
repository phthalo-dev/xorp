//! The terminal view: GPUI element, layout helpers, input decisions and the
//! interactive `TerminalView`.

mod element;
mod find_bar;
mod input;
mod layout;
mod pump;
mod view;

pub use element::{TerminalElement, cell_metrics};
pub use layout::{CellMetrics, StyledRun, layout_row, point_to_cell, size_for_bounds};
pub use view::{INITIAL_SIZE, TerminalEvent, TerminalStatus, TerminalView};
