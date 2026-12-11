use alacritty_terminal::index::{Column, Line, Point};

/// A cell position using alacritty's `Line` semantics.
///
/// Row 0 is the top row of the live screen (the screen as it is when
/// `display_offset` is 0). Rows `0..rows` are the live screen and negative
/// rows are scrollback history. A view converts a click on displayed row `r`
/// to `r - display_offset`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridPoint {
    pub col: u16,
    pub row: i32,
}

impl GridPoint {
    pub(crate) fn to_point(self) -> Point {
        Point::new(Line(self.row), Column(self.col as usize))
    }

    pub(crate) fn from_point(p: Point) -> Self {
        Self {
            col: p.column.0 as u16,
            row: p.line.0,
        }
    }
}

/// Single, double and triple click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Word,
    Line,
}

/// Characters that end a word selection. `-` is deliberately absent.
pub(crate) const WORD_SEPARATORS: &str = " ,\u{2502}`|:\"'()[]{}<>";
