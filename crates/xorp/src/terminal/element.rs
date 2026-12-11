//! GPUI element that paints a `GridSnapshot`.

use gpui::{
    App, BorderStyle, Bounds, ContentMask, Element, ElementId, Font, FontStyle, FontWeight,
    GlobalElementId, Hsla, InspectorElementId, LayoutId, Pixels, ShapedLine, SharedString,
    StrikethroughStyle, Style, TextAlign, TextRun, UnderlineStyle, Window, fill, font, outline,
    point, px, relative, size,
};
use xorp_terminal::GridSnapshot;

use super::layout::{CellMetrics, StyledRun, cursor_cell, layout_row};
use crate::theme::TerminalTheme;

const FONT_FAMILY: &str = "Menlo";
const FONT_SIZE: f32 = 13.;
const LINE_HEIGHT_FACTOR: f32 = 1.2;
/// Used only if the font has no `m` glyph (Menlo always does).
const FALLBACK_CELL_WIDTH: f32 = 7.8;

fn base_font() -> Font {
    font(FONT_FAMILY)
}

fn font_size() -> Pixels {
    px(FONT_SIZE)
}

/// Line height rounded to whole pixels so row quads don't leave seams.
fn cell_height() -> Pixels {
    px((FONT_SIZE * LINE_HEIGHT_FACTOR).round())
}

/// Cell size of the terminal font: the advance of `m` in Menlo 13px by
/// 1.2 × the font size, rounded. `TerminalView` uses this with
/// `size_for_bounds` and `point_to_cell`.
pub fn cell_metrics(window: &mut Window) -> CellMetrics {
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&base_font());
    let width = text_system
        .em_advance(font_id, font_size())
        .unwrap_or(px(FALLBACK_CELL_WIDTH));
    CellMetrics {
        width,
        height: cell_height(),
    }
}

pub struct TerminalElement {
    snapshot: GridSnapshot,
    theme: TerminalTheme,
    focused: bool,
}

impl TerminalElement {
    pub fn new(snapshot: GridSnapshot, theme: TerminalTheme, focused: bool) -> Self {
        Self {
            snapshot,
            theme,
            focused,
        }
    }
}

struct PaintedLine {
    origin: gpui::Point<Pixels>,
    line: ShapedLine,
}

pub struct TerminalPrepaint {
    metrics: CellMetrics,
    backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    lines: Vec<PaintedLine>,
    cursor: Option<Cursor>,
}

struct Cursor {
    bounds: Bounds<Pixels>,
    /// The glyph under a solid cursor, re-drawn in the background color.
    glyph: Option<PaintedLine>,
}

fn text_run(run: &StyledRun, len: usize, color: Hsla) -> TextRun {
    let mut f = base_font();
    if run.bold {
        f.weight = FontWeight::BOLD;
    }
    if run.italic {
        f.style = FontStyle::Italic;
    }
    TextRun {
        len,
        font: f,
        color,
        background_color: None,
        underline: run.underline.then_some(UnderlineStyle {
            thickness: px(1.),
            color: None,
            wavy: false,
        }),
        strikethrough: run.strikeout.then_some(StrikethroughStyle {
            thickness: px(1.),
            color: None,
        }),
    }
}

fn shape(window: &Window, text: &str, run: &StyledRun, color: Hsla, m: CellMetrics) -> ShapedLine {
    let text = SharedString::from(text.to_owned());
    let runs = [text_run(run, text.len(), color)];
    // `force_width` pins each glyph to the cell grid regardless of font
    // fallback. Wide chars are always alone in their run, so it's safe.
    window
        .text_system()
        .shape_line(text, font_size(), &runs, Some(m.width))
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = TerminalPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let m = cell_metrics(window);
        let origin = bounds.origin;
        let cols = self.snapshot.size.cols;
        let mut backgrounds = Vec::new();
        let mut lines = Vec::new();
        let cursor_target = self.snapshot.cursor.map(|(col, row)| {
            let cells = self
                .snapshot
                .rows
                .get(usize::from(row))
                .map_or(&[][..], Vec::as_slice);
            (cursor_cell(cells, col), row)
        });
        let mut cursor_run: Option<StyledRun> = None;

        for (y, row) in self.snapshot.rows.iter().enumerate() {
            let top = origin.y + m.height * y as f32;
            let runs = layout_row(row, &self.theme);
            for (i, run) in runs.iter().enumerate() {
                let end_col = runs.get(i + 1).map_or(cols, |next| next.start_col);
                let left = origin.x + m.width * f32::from(run.start_col);
                if let Some(bg) = run.bg {
                    let span = f32::from(end_col.saturating_sub(run.start_col));
                    backgrounds.push((
                        Bounds::new(point(left, top), size(m.width * span, m.height)),
                        bg,
                    ));
                }
                if !run.text.trim().is_empty() || run.underline || run.strikeout {
                    lines.push(PaintedLine {
                        origin: point(left, top),
                        line: shape(window, &run.text, run, run.fg, m),
                    });
                }
                if let Some((target, cy)) = &cursor_target
                    && usize::from(*cy) == y
                    && (run.start_col..end_col).contains(&target.col)
                {
                    cursor_run = Some(run.clone());
                }
            }
        }

        let cursor = cursor_target.map(|(target, row)| {
            let width = if target.wide { m.width * 2. } else { m.width };
            let cell_origin = point(
                origin.x + m.width * f32::from(target.col),
                origin.y + m.height * f32::from(row),
            );
            // A solid cursor hides its glyph, so re-draw it in the background color.
            let glyph = match (self.focused, &target.glyph, &cursor_run) {
                (true, Some(text), Some(run)) => Some(PaintedLine {
                    origin: cell_origin,
                    line: shape(window, text, run, self.theme.background, m),
                }),
                _ => None,
            };
            Cursor {
                bounds: Bounds::new(cell_origin, size(width, m.height)),
                glyph,
            }
        });

        TerminalPrepaint {
            metrics: m,
            backgrounds,
            lines,
            cursor,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let line_height = prepaint.metrics.height;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, self.theme.background));
            for (cell_bounds, color) in prepaint.backgrounds.drain(..) {
                window.paint_quad(fill(cell_bounds, color));
            }
            for painted in &prepaint.lines {
                // Painting only fails if glyph rasterization fails; skip the run.
                let _ = painted.line.paint(
                    painted.origin,
                    line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                );
            }
            if let Some(cursor) = &prepaint.cursor {
                if self.focused {
                    window.paint_quad(fill(cursor.bounds, self.theme.cursor));
                    if let Some(glyph) = &cursor.glyph {
                        let _ = glyph.line.paint(
                            glyph.origin,
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                } else {
                    window.paint_quad(outline(
                        cursor.bounds,
                        self.theme.cursor,
                        BorderStyle::Solid,
                    ));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_height_is_whole_pixels() {
        assert_eq!(cell_height(), px(16.));
    }
}
