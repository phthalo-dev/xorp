//! Colour themes: Zed theme files resolved into one active [`resolve::Theme`]
//! (see [`global`]), and the terminal's and charts' colours derived from it.

pub mod global;
pub mod picker;
pub mod registry;
pub mod resolve;
pub mod schema;

use gpui::{Hsla, Rgba};

pub use global::ActiveThemeExt;
use resolve::Theme;
use xorp_terminal::TermColor;

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalTheme {
    pub foreground: Hsla,
    pub background: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
    pub ansi: [Hsla; 16],
}

fn rgb8(r: u8, g: u8, b: u8) -> Hsla {
    Rgba {
        r: f32::from(r) / 255.,
        g: f32::from(g) / 255.,
        b: f32::from(b) / 255.,
        a: 1.,
    }
    .into()
}

/// Channel levels of the xterm 6×6×6 color cube.
fn cube_level(v: u8) -> u8 {
    if v == 0 { 0 } else { 55 + 40 * v }
}

impl TerminalTheme {
    /// The terminal's colours in `theme`.
    pub fn from_theme(theme: &Theme) -> Self {
        let c = &theme.colors;
        Self {
            foreground: c.terminal_foreground,
            background: c.terminal_background,
            cursor: c.terminal_cursor,
            selection: c.terminal_selection,
            ansi: c.terminal_ansi,
        }
    }

    pub fn resolve(&self, c: TermColor) -> Hsla {
        match c {
            TermColor::Foreground => self.foreground,
            TermColor::Background => self.background,
            TermColor::Named(i) => self.ansi[usize::from(i & 0x0f)],
            TermColor::Indexed(i) if i < 16 => self.ansi[usize::from(i)],
            TermColor::Indexed(i) if i < 232 => {
                let i = i - 16;
                rgb8(
                    cube_level(i / 36),
                    cube_level((i / 6) % 6),
                    cube_level(i % 6),
                )
            }
            TermColor::Indexed(i) => {
                let level = 8 + 10 * (i - 232);
                rgb8(level, level, level)
            }
            TermColor::Rgb(r, g, b) => rgb8(r, g, b),
        }
    }
}

/// Chart colours, built the same way as [`TerminalTheme`].
#[derive(Clone, Debug, PartialEq)]
pub struct ChartTheme {
    /// Line colour of each series, in order.
    pub series: [Hsla; 4],
    /// The band stacked above series 0 (a lighter tint of it, translucent).
    pub band: Hsla,
    /// Opacity of the fill under a line at the plot's top; it fades to 0 at
    /// the baseline.
    pub fill_alpha: f32,
    pub limit: Hsla,
    pub grid: Hsla,
    pub axis_text: Hsla,
    /// Values in the hover readout.
    pub foreground: Hsla,
    pub crosshair: Hsla,
    pub readout_bg: Hsla,
}

impl ChartTheme {
    /// The chart's colours in `theme`.
    pub fn from_theme(theme: &Theme) -> Self {
        let c = &theme.colors;
        Self {
            series: c.chart_series,
            band: c.chart_band,
            fill_alpha: 0.30,
            limit: c.chart_limit,
            grid: c.chart_grid,
            axis_text: c.chart_axis,
            foreground: c.text,
            crosshair: c.chart_crosshair,
            readout_bg: c.chart_readout_background,
        }
    }
}
