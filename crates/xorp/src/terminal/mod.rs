//! Terminal grid rendering: pure layout helpers plus the GPUI element.

mod element;
mod layout;

pub use element::{TerminalElement, cell_metrics};
pub use layout::{CellMetrics, StyledRun, layout_row, point_to_cell, size_for_bounds};
