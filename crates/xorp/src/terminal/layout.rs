//! Pure grid layout helpers: style runs, hit testing and sizing.

use gpui::{Hsla, Pixels, Point, Size};
use xorp_terminal::{CellFlags, GridPoint, SnapshotCell, TermSize};

use crate::theme::TerminalTheme;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellMetrics {
    pub width: Pixels,
    pub height: Pixels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyledRun {
    pub start_col: u16,
    pub text: String,
    pub fg: Hsla,
    pub bg: Option<Hsla>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
}

/// Foreground alpha for `DIM` cells.
const DIM_ALPHA: f32 = 0.66;

/// Splits a row into runs of identically styled text. Runs tile the row:
/// a run spans from its `start_col` to the next run's (or the row end).
/// Wide chars always get a run of their own, so every other run is exactly
/// one column per char and can be shaped on the cell grid.
pub fn layout_row(row: &[SnapshotCell], theme: &TerminalTheme) -> Vec<StyledRun> {
    let mut runs: Vec<StyledRun> = Vec::new();
    let mut prev_wide = false;
    for (col, cell) in row.iter().enumerate() {
        if cell.flags.contains(CellFlags::WIDE_SPACER) {
            continue;
        }
        let flags = cell.flags;
        let mut fg = theme.resolve(cell.fg);
        let mut bg = theme.resolve(cell.bg);
        if flags.contains(CellFlags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.selected {
            // Use the un-swapped fg so selected INVERSE cells (vim/less status
            // bars) stay readable on the selection color. A translucent
            // selection is laid over the cell's own background so the run
            // background stays opaque.
            bg = theme.resolve(cell.bg).blend(theme.selection);
            let plain_fg = theme.resolve(cell.fg);
            fg = if plain_fg == theme.background || plain_fg == bg {
                theme.foreground
            } else {
                plain_fg
            };
        }
        if flags.contains(CellFlags::DIM) {
            fg.a *= DIM_ALPHA;
        }
        if flags.contains(CellFlags::HIDDEN) {
            fg = bg;
        }
        let bg = (bg != theme.background).then_some(bg);
        let wide = flags.contains(CellFlags::WIDE);

        let mut text = String::new();
        text.push(cell.ch);
        if let Some(zw) = &cell.zerowidth {
            text.push_str(zw);
        }

        let style = StyledRun {
            start_col: col as u16,
            text,
            fg,
            bg,
            bold: flags.contains(CellFlags::BOLD),
            italic: flags.contains(CellFlags::ITALIC),
            underline: flags.contains(CellFlags::UNDERLINE),
            strikeout: flags.contains(CellFlags::STRIKEOUT),
        };
        match runs.last_mut() {
            Some(last) if !wide && !prev_wide && same_style(last, &style) => {
                last.text.push_str(&style.text);
            }
            _ => runs.push(style),
        }
        prev_wide = wide;
    }
    runs
}

fn same_style(a: &StyledRun, b: &StyledRun) -> bool {
    a.fg == b.fg
        && a.bg == b.bg
        && a.bold == b.bold
        && a.italic == b.italic
        && a.underline == b.underline
        && a.strikeout == b.strikeout
}

/// What the cursor covers: its first column, whether it spans a wide char,
/// and the glyph to redraw under a solid block (`None` for blanks and
/// `HIDDEN` cells).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorCell {
    pub col: u16,
    pub wide: bool,
    pub glyph: Option<String>,
}

pub fn cursor_cell(row: &[SnapshotCell], col: u16) -> CursorCell {
    let is = |c: u16, flag: CellFlags| {
        row.get(usize::from(c))
            .is_some_and(|cell| cell.flags.contains(flag))
    };
    // A cursor on the right half of a wide char covers the whole char.
    let col = if col > 0 && is(col, CellFlags::WIDE_SPACER) && is(col - 1, CellFlags::WIDE) {
        col - 1
    } else {
        col
    };
    let Some(cell) = row.get(usize::from(col)) else {
        return CursorCell {
            col,
            wide: false,
            glyph: None,
        };
    };
    let glyph = (!cell.ch.is_whitespace() && !cell.flags.contains(CellFlags::HIDDEN)).then(|| {
        let mut text = cell.ch.to_string();
        if let Some(zw) = &cell.zerowidth {
            text.push_str(zw);
        }
        text
    });
    CursorCell {
        col,
        wide: cell.flags.contains(CellFlags::WIDE),
        glyph,
    }
}

/// Maps a window position to a grid cell in live-screen coordinates
/// (row 0 = top of the live screen, negative = scrollback), clamped to the
/// visible grid.
pub fn point_to_cell(
    pos: Point<Pixels>,
    origin: Point<Pixels>,
    m: CellMetrics,
    size: TermSize,
    display_offset: usize,
) -> GridPoint {
    let cell_index = |delta: Pixels, extent: Pixels, count: u16| -> u16 {
        let i = (delta / extent).floor();
        let max = count.saturating_sub(1);
        if i.is_nan() || i < 0. {
            0
        } else {
            (i.min(f32::from(max))) as u16
        }
    };
    let col = cell_index(pos.x - origin.x, m.width, size.cols);
    let viewport_row = cell_index(pos.y - origin.y, m.height, size.rows);
    GridPoint {
        col,
        row: i32::from(viewport_row) - display_offset as i32,
    }
}

/// Grid size that fits in `bounds`, never smaller than 2 cols × 1 row.
pub fn size_for_bounds(bounds: Size<Pixels>, m: CellMetrics) -> TermSize {
    // `as u16` saturates and maps NaN to 0, so degenerate metrics stay safe.
    let fit = |extent: Pixels, cell: Pixels, min: u16| -> u16 {
        ((extent / cell).floor() as u16).max(min)
    };
    TermSize {
        cols: fit(bounds.width, m.width, 2),
        rows: fit(bounds.height, m.height, 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::resolve::xorp_dark;
    use gpui::{point, px, size};
    use xorp_terminal::TermColor;

    fn cell(ch: char, fg: TermColor) -> SnapshotCell {
        SnapshotCell {
            ch,
            zerowidth: None,
            fg,
            bg: TermColor::Background,
            flags: CellFlags::empty(),
            selected: false,
        }
    }

    fn metrics() -> CellMetrics {
        CellMetrics {
            width: px(8.),
            height: px(16.),
        }
    }

    fn rgb_u8(c: Hsla) -> (u8, u8, u8) {
        let c = c.to_rgb();
        (
            (c.r * 255.).round() as u8,
            (c.g * 255.).round() as u8,
            (c.b * 255.).round() as u8,
        )
    }

    #[test]
    fn layout_row_merges_same_style() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let red = TermColor::Named(1);
        let row = [
            cell('a', red),
            cell('b', red),
            cell('c', TermColor::Foreground),
        ];
        let runs = layout_row(&row, &theme);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].start_col, runs[0].text.as_str()), (0, "ab"));
        assert_eq!(runs[0].fg, theme.ansi[1]);
        assert_eq!((runs[1].start_col, runs[1].text.as_str()), (2, "c"));
        assert_eq!(runs[1].fg, theme.foreground);
        assert_eq!(runs[1].bg, None);
    }

    #[test]
    fn inverse_swaps_fg_bg() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let mut c = cell('x', TermColor::Foreground);
        c.flags = CellFlags::INVERSE;
        let runs = layout_row(&[c], &theme);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].fg, theme.background);
        assert_eq!(runs[0].bg, Some(theme.foreground));
    }

    #[test]
    fn wide_spacer_cells_are_skipped() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let mut wide = cell('中', TermColor::Foreground);
        wide.flags = CellFlags::WIDE;
        let mut spacer = cell(' ', TermColor::Foreground);
        spacer.flags = CellFlags::WIDE_SPACER;
        let row = [wide, spacer, cell('a', TermColor::Foreground)];
        let runs = layout_row(&row, &theme);
        let text: String = runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(text, "中a");
        let a = runs.iter().find(|r| r.text.ends_with('a')).unwrap();
        assert_eq!(a.start_col + a.text.chars().count() as u16 - 1, 2);
        assert_eq!(runs.last().unwrap().start_col, 2);
    }

    #[test]
    fn selected_cells_get_selection_bg() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let mut c = cell('s', TermColor::Foreground);
        c.selected = true;
        let row = [c, cell('t', TermColor::Foreground)];
        let runs = layout_row(&row, &theme);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].bg, Some(theme.selection));
        assert_eq!(runs[1].bg, None);
    }

    #[test]
    fn translucent_selection_blends_over_cell_bg() {
        let mut theme = TerminalTheme::from_theme(&xorp_dark());
        theme.selection = gpui::rgba(0xffffff80).into();
        theme.background = gpui::rgba(0x000000ff).into();
        let mut c = cell('s', TermColor::Foreground);
        c.selected = true;
        let runs = layout_row(&[c], &theme);
        let bg = runs[0].bg.expect("selected run has a background").to_rgb();
        let half = 128. / 255.;
        for ch in [bg.r, bg.g, bg.b] {
            assert!((ch - half).abs() <= 1. / 255., "channel {ch} not ~#80");
        }
        assert_eq!(bg.a, 1.);
    }

    #[test]
    fn zerowidth_is_appended_to_base_char() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let mut c = cell('e', TermColor::Foreground);
        c.zerowidth = Some("\u{301}".into());
        let runs = layout_row(&[c, cell('x', TermColor::Foreground)], &theme);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].text, "e\u{301}x");
    }

    #[test]
    fn dim_and_hidden_adjust_fg() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let mut dim = cell('d', TermColor::Foreground);
        dim.flags = CellFlags::DIM | CellFlags::BOLD;
        let mut hidden = cell('h', TermColor::Foreground);
        hidden.flags = CellFlags::HIDDEN;
        let runs = layout_row(&[dim, hidden], &theme);
        assert!((runs[0].fg.a - 0.66).abs() < 1e-3);
        assert!(runs[0].bold);
        assert_eq!(runs[1].fg, theme.background);
    }

    #[test]
    fn point_to_cell_maps_and_clamps() {
        let sz = TermSize { cols: 80, rows: 24 };
        let origin = point(px(0.), px(0.));
        let p = point_to_cell(point(px(17.), px(33.)), origin, metrics(), sz, 0);
        assert_eq!(p, GridPoint { col: 2, row: 2 });
        let far = point_to_cell(point(px(5000.), px(5000.)), origin, metrics(), sz, 0);
        assert_eq!(far, GridPoint { col: 79, row: 23 });
        let neg = point_to_cell(point(px(-10.), px(-10.)), origin, metrics(), sz, 0);
        assert_eq!(neg, GridPoint { col: 0, row: 0 });
    }

    #[test]
    fn point_to_cell_applies_display_offset() {
        let sz = TermSize { cols: 80, rows: 24 };
        let origin = point(px(10.), px(20.));
        let p = point_to_cell(point(px(27.), px(53.)), origin, metrics(), sz, 5);
        assert_eq!(p, GridPoint { col: 2, row: -3 });
    }

    #[test]
    fn size_for_bounds_floors() {
        let sz = size_for_bounds(size(px(805.), px(330.)), metrics());
        assert_eq!(
            sz,
            TermSize {
                cols: 100,
                rows: 20
            }
        );
    }

    #[test]
    fn size_for_bounds_has_minimum() {
        let sz = size_for_bounds(size(px(0.), px(0.)), metrics());
        assert_eq!(sz, TermSize { cols: 2, rows: 1 });
    }

    #[test]
    fn indexed_colors_resolve() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        assert_eq!(rgb_u8(theme.resolve(TermColor::Indexed(196))), (255, 0, 0));
        assert_eq!(rgb_u8(theme.resolve(TermColor::Indexed(232))), (8, 8, 8));
        assert_eq!(rgb_u8(theme.resolve(TermColor::Indexed(16))), (0, 0, 0));
        assert_eq!(
            rgb_u8(theme.resolve(TermColor::Indexed(255))),
            (238, 238, 238)
        );
    }

    #[test]
    fn selected_inverse_cell_stays_readable() {
        let theme = TerminalTheme::from_theme(&xorp_dark());
        let mut c = cell('v', TermColor::Foreground);
        c.flags = CellFlags::INVERSE;
        c.selected = true;
        let mut red = cell('r', TermColor::Named(1));
        red.flags = CellFlags::INVERSE;
        red.selected = true;
        let mut bg_fg = cell('b', TermColor::Background);
        bg_fg.flags = CellFlags::INVERSE;
        bg_fg.selected = true;
        let runs = layout_row(&[c, red, bg_fg], &theme);
        assert_eq!(runs.len(), 3);
        assert!(runs.iter().all(|r| r.bg == Some(theme.selection)));
        assert_eq!(runs[0].fg, theme.foreground);
        assert_eq!(runs[1].fg, theme.ansi[1]);
        // Un-swapped fg is the background color: fall back to foreground.
        assert_eq!(runs[2].fg, theme.foreground);
    }

    #[test]
    fn cursor_cell_plain_and_whitespace() {
        let row = [
            cell('x', TermColor::Foreground),
            cell(' ', TermColor::Foreground),
        ];
        assert_eq!(
            cursor_cell(&row, 0),
            CursorCell {
                col: 0,
                wide: false,
                glyph: Some("x".into())
            }
        );
        assert_eq!(
            cursor_cell(&row, 1),
            CursorCell {
                col: 1,
                wide: false,
                glyph: None
            }
        );
        // Past the row (e.g. a stale snapshot): a plain 1-cell block.
        assert_eq!(
            cursor_cell(&row, 5),
            CursorCell {
                col: 5,
                wide: false,
                glyph: None
            }
        );
    }

    #[test]
    fn cursor_cell_hidden_has_no_glyph() {
        let mut c = cell('s', TermColor::Foreground);
        c.flags = CellFlags::HIDDEN;
        assert_eq!(cursor_cell(&[c], 0).glyph, None);
    }

    #[test]
    fn cursor_cell_on_wide_spacer_snaps_to_wide_char() {
        let mut wide = cell('中', TermColor::Foreground);
        wide.flags = CellFlags::WIDE;
        let mut spacer = cell(' ', TermColor::Foreground);
        spacer.flags = CellFlags::WIDE_SPACER;
        let row = [cell('a', TermColor::Foreground), wide, spacer];
        let expected = CursorCell {
            col: 1,
            wide: true,
            glyph: Some("中".into()),
        };
        assert_eq!(cursor_cell(&row, 2), expected);
        assert_eq!(cursor_cell(&row, 1), expected);
    }
}
