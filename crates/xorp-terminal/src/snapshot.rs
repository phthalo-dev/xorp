use bitflags::bitflags;

use crate::model::TermSize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermColor {
    /// ANSI colors 0..=15.
    Named(u8),
    Foreground,
    Background,
    /// 256-color palette entries 16..=255.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
    pub struct CellFlags: u16 {
        const BOLD        = 1 << 0;
        const DIM         = 1 << 1;
        const ITALIC      = 1 << 2;
        const UNDERLINE   = 1 << 3;
        const STRIKEOUT   = 1 << 4;
        const INVERSE     = 1 << 5;
        const HIDDEN      = 1 << 6;
        const WIDE        = 1 << 7;
        const WIDE_SPACER = 1 << 8;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotCell {
    pub ch: char,
    pub zerowidth: Option<String>,
    pub fg: TermColor,
    pub bg: TermColor,
    pub flags: CellFlags,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridSnapshot {
    pub size: TermSize,
    /// `rows[y]` always has `size.cols` cells.
    pub rows: Vec<Vec<SnapshotCell>>,
    /// (col, row); `None` when hidden or scrolled out of the viewport.
    pub cursor: Option<(u16, u16)>,
    pub display_offset: usize,
}
