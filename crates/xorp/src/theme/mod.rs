//! Terminal and chart colour themes. M1 ships one fixed dark palette; full
//! Zed-format themes arrive in M6.

pub mod registry;
pub mod resolve;
pub mod schema;

use gpui::{Hsla, Rgba};
use xorp_terminal::TermColor;

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalTheme {
    pub foreground: Hsla,
    pub background: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
    pub ansi: [Hsla; 16],
}

/// `0xRRGGBB` to an opaque `Hsla`.
fn hex(rgb: u32) -> Hsla {
    rgb8((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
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
    /// One Dark–inspired palette (Zed's default dark look).
    pub fn default_dark() -> Self {
        Self {
            foreground: hex(0xabb2bf),
            background: hex(0x282c34),
            cursor: hex(0x528bff),
            selection: hex(0x3e4451),
            ansi: [
                hex(0x3f4451), // black
                hex(0xe06c75), // red
                hex(0x98c379), // green
                hex(0xe5c07b), // yellow
                hex(0x61afef), // blue
                hex(0xc678dd), // magenta
                hex(0x56b6c2), // cyan
                hex(0xd7dae0), // white
                hex(0x5c6370), // bright black
                hex(0xea858b), // bright red
                hex(0xaad581), // bright green
                hex(0xffd885), // bright yellow
                hex(0x85c1ff), // bright blue
                hex(0xd398eb), // bright magenta
                hex(0x6ed5de), // bright cyan
                hex(0xfafafa), // bright white
            ],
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
    /// Fits [`TerminalTheme::default_dark`]: its blue, magenta, cyan and
    /// green for the series, its comment grey for the limit.
    pub fn default_dark() -> Self {
        Self {
            series: [hex(0x61afef), hex(0xc678dd), hex(0x56b6c2), hex(0x98c379)],
            band: hex(0xa8d2f7).opacity(0.32),
            fill_alpha: 0.30,
            limit: hex(0x7f848e),
            grid: hex(0xabb2bf).opacity(0.07),
            axis_text: hex(0x7f848e),
            foreground: hex(0xabb2bf),
            crosshair: hex(0xabb2bf).opacity(0.28),
            readout_bg: hex(0x21252b).opacity(0.96),
        }
    }
}
