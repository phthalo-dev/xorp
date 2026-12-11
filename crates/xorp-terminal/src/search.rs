use crate::selection::GridPoint;

/// An inclusive match range, in `GridPoint` coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub start: GridPoint,
    pub end: GridPoint,
}
