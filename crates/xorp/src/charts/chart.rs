//! The chart view: one or more series against an optional limit, drawn
//! with GPUI's own paths inside a `canvas`, with a hover readout.
//!
//! Embed it with [`embed`], which caches the view: hovering one chart
//! redraws that chart only.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, Context, Entity, FontFeatures, Hsla, InteractiveElement, IntoElement,
    LineCap, LineJoin, MouseMoveEvent, ParentElement, PathBuilder, PathStyle, Pixels, Render,
    SharedString, StatefulInteractiveElement, StrokeOptions, StyleRefinement, Styled, Window,
    canvas, div, fill, linear_color_stop, linear_gradient, point, prelude::FluentBuilder, px, quad,
    relative, size,
};
use proxmox_api::Timeframe;

use super::series::{
    ChartData, Point, Series, Unit, civil_from_days, downsample, format_value, local_offset,
    monotone_curve, nice_ticks, segments, time_ticks,
};
use crate::theme::{ActiveThemeExt, ChartTheme};

pub const CHART_HEIGHT: Pixels = px(140.);
pub const NO_DATA: &str = "No data for this range.";

/// Space above the plot, for the top gridline's label.
const TOP: f32 = 16.;
/// Space below the plot, for the time labels.
const BOTTOM: f32 = 20.;
const LABEL_SIZE: Pixels = px(10.);
const LINE_WIDTH: f32 = 1.5;
/// Gridlines asked of `nice_ticks`; it gives 3 or 4 with the baseline.
const TICKS: usize = 3;
const DOT_RADIUS: f32 = 3.5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChartState {
    Loading,
    Ready,
    Empty,
    Error(String),
}

pub struct Chart {
    data: Option<Rc<ChartData>>,
    timeframe: Timeframe,
    state: ChartState,
    /// Index of the raw sample under the pointer.
    hover: Option<usize>,
    /// Where the pointer last was, to keep the readout under it when the
    /// data refreshes.
    pointer_x: Option<Pixels>,
    /// The element's bounds as last laid out, for mapping the pointer.
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(test)]
    renders: usize,
}

/// What the chart's box shows.
enum Show {
    Skeleton,
    Message(SharedString),
    Plot(Rc<ChartData>),
}

impl Chart {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            data: None,
            timeframe: Timeframe::Hour,
            state: ChartState::Loading,
            hover: None,
            pointer_x: None,
            bounds: Rc::default(),
            #[cfg(test)]
            renders: 0,
        }
    }

    pub fn set_data(&mut self, data: Option<ChartData>, tf: Timeframe, cx: &mut Context<Self>) {
        // A refresh under the pointer keeps the readout at the pointer's
        // position, which may now be a different sample.
        let same = tf == self.timeframe;
        self.data = data.map(Rc::new);
        self.timeframe = tf;
        self.hover = match (self.hover, self.pointer_x, self.bounds.get(), same) {
            (Some(_), Some(x), Some(b), true) => self
                .data
                .as_ref()
                .and_then(|d| d.series.first())
                .and_then(|s| x_to_index(x, plot_bounds(b), &s.points)),
            _ => None,
        };
        cx.notify();
    }

    pub fn set_state(&mut self, state: ChartState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }

    pub fn hover(&self) -> Option<usize> {
        self.hover
    }

    /// Tests: how many times it was rendered.
    #[cfg(test)]
    pub(crate) fn renders(&self) -> usize {
        self.renders
    }

    /// A refresh (`Loading` with data already here) keeps drawing the data;
    /// the skeleton is only for a first load.
    fn show(&self) -> Show {
        let drawable = self.data.clone().filter(|d| has_values(d));
        match (&self.state, drawable) {
            (ChartState::Error(text), _) => Show::Message(text.clone().into()),
            (ChartState::Empty, _) => Show::Message(NO_DATA.into()),
            (ChartState::Loading | ChartState::Ready, Some(d)) => Show::Plot(d),
            (ChartState::Loading, None) => Show::Skeleton,
            (ChartState::Ready, None) => Show::Message(NO_DATA.into()),
        }
    }

    fn on_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let hover = match (self.show(), self.bounds.get()) {
            (Show::Plot(d), Some(b)) => d
                .series
                .first()
                .and_then(|s| x_to_index(e.position.x, plot_bounds(b), &s.points)),
            _ => None,
        };
        self.pointer_x = hover.map(|_| e.position.x);
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    fn on_leave(&mut self, cx: &mut Context<Self>) {
        self.pointer_x = None;
        if self.hover.take().is_some() {
            cx.notify();
        }
    }
}

fn has_values(d: &ChartData) -> bool {
    d.series
        .iter()
        .any(|s| s.points.iter().any(|p| p.v.is_some()))
}

/// The plot area inside the element: room above for the top label and
/// below for the time labels; the full width.
fn plot_bounds(b: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(
        point(b.origin.x, b.origin.y + px(TOP)),
        size(b.size.width, (b.size.height - px(TOP + BOTTOM)).max(px(1.))),
    )
}

fn time_range(points: &[Point]) -> Option<(i64, i64)> {
    Some((points.first()?.t, points.last()?.t))
}

/// The nearest raw sample to `x`, by time; `x` and `bounds` share a space.
/// Off either end clamps to the first or last sample.
pub fn x_to_index(x: Pixels, bounds: Bounds<Pixels>, points: &[Point]) -> Option<usize> {
    let (t0, t1) = time_range(points)?;
    let w = f32::from(bounds.size.width);
    let frac = if w > 0.0 {
        (f32::from(x - bounds.origin.x) / w).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let t = t0 as f64 + f64::from(frac) * (t1 - t0) as f64;
    let i = points.partition_point(|p| (p.t as f64) < t);
    if i == 0 {
        return Some(0);
    }
    if i >= points.len() {
        return Some(points.len() - 1);
    }
    let nearer_before = t - points[i - 1].t as f64 <= points[i].t as f64 - t;
    Some(if nearer_before { i - 1 } else { i })
}

/// Maps times and values into a plot's bounds.
#[derive(Clone, Copy)]
struct Scale {
    t0: i64,
    t1: i64,
    y_max: f64,
    plot: Bounds<Pixels>,
}

impl Scale {
    fn new(data: &ChartData, plot: Bounds<Pixels>) -> Option<Self> {
        let ranges = data.series.iter().filter_map(|s| time_range(&s.points));
        let (t0, t1) = ranges.fold(None, |acc: Option<(i64, i64)>, (a, b)| {
            Some(acc.map_or((a, b), |(x, y)| (x.min(a), y.max(b))))
        })?;
        let y_max = *y_ticks(data).last()?;
        Some(Self {
            t0,
            t1,
            y_max,
            plot,
        })
    }

    fn x(&self, t: i64) -> f32 {
        let left = f32::from(self.plot.origin.x);
        let w = f32::from(self.plot.size.width);
        if self.t1 <= self.t0 {
            return left + w / 2.0;
        }
        left + ((t - self.t0) as f64 / (self.t1 - self.t0) as f64) as f32 * w
    }

    fn y(&self, v: f64) -> f32 {
        let bottom = f32::from(self.plot.bottom());
        let h = f32::from(self.plot.size.height);
        let frac = if self.y_max > 0.0 {
            (v / self.y_max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        bottom - frac as f32 * h
    }

    fn baseline(&self) -> f32 {
        f32::from(self.plot.bottom())
    }
}

/// Gridline values: round numbers from 0 up past the data, its band and its
/// limit. Percent (CPU, a share of the cores) is always 0-100.
fn y_ticks(data: &ChartData) -> Vec<f64> {
    if data.unit == Unit::Percent {
        return nice_ticks(100.0, Unit::Percent, TICKS);
    }
    let vals = |s: &Series| s.points.iter().filter_map(|p| p.v).collect::<Vec<_>>();
    let mut max = data
        .series
        .iter()
        .flat_map(vals)
        .chain(data.limit)
        .fold(0.0f64, f64::max);
    if let (Some(band), Some(first)) = (&data.band, data.series.first()) {
        max = stacked(first, band)
            .iter()
            .filter_map(|p| p.v)
            .fold(max, f64::max);
    }
    nice_ticks(max, data.unit, TICKS)
}

/// `base` + `band` wherever both are present; a gap otherwise.
fn stacked(base: &Series, band: &Series) -> Vec<Point> {
    base.points
        .iter()
        .zip(&band.points)
        .map(|(b, c)| Point {
            t: b.t,
            v: b.v.zip(c.v).map(|(b, c)| b + c),
        })
        .collect()
}

/// `base` wherever `band` is present too, so its gaps match [`stacked`].
fn band_floor(base: &Series, band: &Series) -> Vec<Point> {
    base.points
        .iter()
        .zip(&band.points)
        .map(|(b, c)| Point {
            t: b.t,
            v: c.v.and(b.v),
        })
        .collect()
}

fn project(points: &[Point], scale: &Scale, max_points: usize) -> Vec<Vec<(f32, f32)>> {
    segments(&downsample(points, max_points))
        .into_iter()
        .map(|seg| {
            seg.into_iter()
                .map(|(t, v)| (scale.x(t), scale.y(v)))
                .collect()
        })
        .collect()
}

/// Each series' points in the plot's space, downsampled to about
/// `max_points` and split into segments at gaps.
pub fn plot_points(
    data: &ChartData,
    bounds: Bounds<Pixels>,
    max_points: usize,
) -> Vec<Vec<Vec<(f32, f32)>>> {
    let Some(scale) = Scale::new(data, bounds) else {
        return vec![Vec::new(); data.series.len()];
    };
    data.series
        .iter()
        .map(|s| project(&s.points, &scale, max_points))
        .collect()
}

/// The chart as the app places it: full width, [`CHART_HEIGHT`] tall, and
/// cached, so a hover redraws only this chart.
pub fn embed(chart: &Entity<Chart>) -> impl IntoElement + use<> {
    chart
        .clone()
        .cached(StyleRefinement::default().w_full().h(CHART_HEIGHT))
}

fn pt(p: (f32, f32)) -> gpui::Point<Pixels> {
    point(px(p.0), px(p.1))
}

/// Appends a monotone curve through `pts`, from the current point at
/// `pts[0]`.
fn curve_through(b: &mut PathBuilder, pts: &[(f32, f32)]) {
    for [c1, c2, end] in monotone_curve(pts) {
        b.cubic_bezier_to(pt(end), pt(c1), pt(c2));
    }
}

/// The same curve as [`curve_through`], walked from the last point back.
fn curve_back(b: &mut PathBuilder, pts: &[(f32, f32)]) {
    let curve = monotone_curve(pts);
    for (k, [c1, c2, _]) in curve.iter().enumerate().rev() {
        b.cubic_bezier_to(pt(pts[k]), pt(*c2), pt(*c1));
    }
}

fn stroke(width: f32) -> PathBuilder {
    PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }))
}

fn hline(window: &mut Window, plot: Bounds<Pixels>, y: f32, color: Hsla) {
    window.paint_quad(fill(
        Bounds::new(
            point(plot.origin.x, px(y.round())),
            size(plot.size.width, px(1.)),
        ),
        color,
    ));
}

fn dot(window: &mut Window, at: (f32, f32), r: f32, color: Hsla, ring: Option<Hsla>) {
    let ring_w = if ring.is_some() { 1.5 } else { 0.0 };
    let r = r + ring_w;
    window.paint_quad(quad(
        Bounds::new(
            point(px(at.0 - r), px(at.1 - r)),
            size(px(2. * r), px(2. * r)),
        ),
        px(r),
        color,
        px(ring_w),
        ring.unwrap_or(color),
        Default::default(),
    ));
}

/// The area under each segment, filled with a gradient that fades from the
/// plot's top to its baseline. GPUI spans a gradient over the path's own
/// bounds, so a zero-area contour along the plot's top (out and straight
/// back, winding 0, so it paints nothing) stretches the bounds to the top:
/// every chart's fill then fades the same way, whatever its peak.
fn paint_fill(
    window: &mut Window,
    segs: &[Vec<(f32, f32)>],
    scale: &Scale,
    color: Hsla,
    alpha: f32,
) {
    let mut b = PathBuilder::fill();
    let base = scale.baseline();
    let mut any = false;
    for seg in segs.iter().filter(|s| s.len() > 1) {
        b.move_to(pt((seg[0].0, base)));
        b.line_to(pt(seg[0]));
        curve_through(&mut b, seg);
        b.line_to(pt((seg[seg.len() - 1].0, base)));
        b.close();
        any = true;
    }
    if !any {
        return;
    }
    let plot = scale.plot;
    let top = f32::from(plot.top());
    b.move_to(pt((f32::from(plot.left()), top)));
    b.line_to(pt((f32::from(plot.right()), top)));
    b.close();
    if let Ok(path) = b.build() {
        window.paint_path(
            path,
            // The fill fades the series colour itself; no role is a gradient.
            linear_gradient(
                180.,
                linear_color_stop(color.opacity(alpha), 0.),
                linear_color_stop(color.opacity(0.), 1.),
            ),
        );
    }
}

fn paint_line(window: &mut Window, segs: &[Vec<(f32, f32)>], color: Hsla) {
    let mut b = stroke(LINE_WIDTH);
    let mut any = false;
    for seg in segs {
        if let [single] = seg.as_slice() {
            // A lone sample between gaps: a dot, so it isn't lost.
            dot(window, *single, LINE_WIDTH, color, None);
            continue;
        }
        b.move_to(pt(seg[0]));
        curve_through(&mut b, seg);
        any = true;
    }
    if any && let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn paint_band(
    window: &mut Window,
    top: &[Vec<(f32, f32)>],
    floor: &[Vec<(f32, f32)>],
    color: Hsla,
) {
    let mut b = PathBuilder::fill();
    let mut any = false;
    for (hi, lo) in top.iter().zip(floor) {
        if hi.len() < 2 || lo.len() < 2 {
            continue;
        }
        b.move_to(pt(hi[0]));
        curve_through(&mut b, hi);
        b.line_to(pt(lo[lo.len() - 1]));
        curve_back(&mut b, lo);
        b.close();
        any = true;
    }
    if any && let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

fn paint_limit(window: &mut Window, scale: &Scale, limit: f64, color: Hsla) {
    let y = scale.y(limit).round() + 0.5;
    let mut b = stroke(1.).dash_array(&[px(4.), px(3.)]);
    b.move_to(pt((f32::from(scale.plot.left()), y)));
    b.line_to(pt((f32::from(scale.plot.right()), y)));
    if let Ok(path) = b.build() {
        window.paint_path(path, color);
    }
}

struct Frame {
    data: Rc<ChartData>,
    hover: Option<usize>,
    theme: ChartTheme,
    ring: Hsla,
}

fn paint_plot(bounds: Bounds<Pixels>, f: Frame, window: &mut Window) {
    let plot = plot_bounds(bounds);
    let Some(scale) = Scale::new(&f.data, plot) else {
        return;
    };
    let th = &f.theme;
    let limit_y = f.data.limit.map(|l| scale.y(l).round());
    for v in y_ticks(&f.data) {
        let y = scale.y(v);
        if limit_y.is_some_and(|l| (l - y.round()).abs() < 2.) {
            continue;
        }
        hline(window, plot, y, th.grid);
    }

    let max_points = ((f32::from(plot.size.width) / 2.).max(2.)) as usize;
    let lines = plot_points(&f.data, plot, max_points);
    let color = |i: usize| th.series[i % th.series.len()];
    for (i, segs) in lines.iter().enumerate().rev() {
        let alpha = if i == 0 {
            th.fill_alpha
        } else {
            th.fill_alpha * 0.5
        };
        paint_fill(window, segs, &scale, color(i), alpha);
    }
    if let (Some(band), Some(first)) = (&f.data.band, f.data.series.first()) {
        let top = project(&stacked(first, band), &scale, max_points);
        let floor = project(&band_floor(first, band), &scale, max_points);
        paint_band(window, &top, &floor, th.band);
    }
    for (i, segs) in lines.iter().enumerate().rev() {
        paint_line(window, segs, color(i));
    }
    if let Some(limit) = f.data.limit {
        paint_limit(window, &scale, limit, th.limit);
    }

    if let Some(i) = f.hover {
        let Some(t) = f
            .data
            .series
            .first()
            .and_then(|s| s.points.get(i))
            .map(|p| p.t)
        else {
            return;
        };
        let x = scale.x(t).round();
        window.paint_quad(fill(
            Bounds::new(point(px(x), plot.top()), size(px(1.), plot.size.height)),
            th.crosshair,
        ));
        for (k, s) in f.data.series.iter().enumerate() {
            if let Some(v) = s.points.get(i).and_then(|p| p.v) {
                dot(
                    window,
                    (x + 0.5, scale.y(v)),
                    DOT_RADIUS,
                    color(k),
                    Some(f.ring),
                );
            }
        }
    }
}

fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

fn label(text: impl Into<SharedString>, color: Hsla) -> gpui::Div {
    div()
        .text_size(LABEL_SIZE)
        .line_height(px(12.))
        .text_color(color)
        .font_features(tabular())
        .whitespace_nowrap()
        .child(text.into())
}

/// The band's swatch in the readout: the band, translucent as drawn, over
/// the readout's background. Made opaque instead, a band derived from
/// series 0 would match series 0's swatch.
fn band_swatch(th: &ChartTheme) -> Hsla {
    th.readout_bg.blend(th.band)
}

/// A sample's time for the readout, in local time.
fn readout_time(t: i64, tf: Timeframe) -> String {
    const DAY: i64 = 86_400;
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let l = t + local_offset(t);
    let days = l.div_euclid(DAY);
    let secs = l.rem_euclid(DAY);
    let hhmm = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    let (_, m, d) = civil_from_days(days);
    let date = format!("{} {d}", MONTHS[m as usize - 1]);
    match tf {
        Timeframe::Hour | Timeframe::Day => hhmm,
        Timeframe::Week => format!("{} {hhmm}", WEEKDAYS[(days + 4).rem_euclid(7) as usize]),
        Timeframe::Month | Timeframe::Year => format!("{date} {hhmm}"),
    }
}

impl Chart {
    fn axis_labels(&self, data: &ChartData, th: &ChartTheme) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let height = f32::from(CHART_HEIGHT);
        let plot = plot_bounds(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1.), CHART_HEIGHT),
        ));
        let Some(scale) = Scale::new(data, plot) else {
            return out;
        };
        for v in y_ticks(data).into_iter().filter(|v| *v > 0.0) {
            out.push(
                label(format_value(v, data.unit), th.axis_text)
                    .absolute()
                    .left_0()
                    .top(px(scale.y(v) - 13.))
                    .into_any_element(),
            );
        }
        if let Some(limit) = data.limit {
            out.push(
                label(format_value(limit, data.unit), th.limit)
                    .absolute()
                    .right_0()
                    .top(px(scale.y(limit).round() - 13.))
                    .into_any_element(),
            );
        }
        if let Some((t0, t1)) = (scale.t1 > scale.t0).then_some((scale.t0, scale.t1)) {
            for (t, text) in time_ticks(t0, t1, self.timeframe) {
                let frac = (t - t0) as f32 / (t1 - t0) as f32;
                // Too near an edge to centre without clipping.
                if !(0.04..=0.96).contains(&frac) {
                    continue;
                }
                out.push(
                    div()
                        .absolute()
                        .top(px(height - BOTTOM + 5.))
                        .left(relative(frac))
                        .w_0()
                        .flex()
                        .justify_center()
                        .child(label(text, th.axis_text))
                        .into_any_element(),
                );
            }
        }
        out
    }

    fn readout(&self, data: &ChartData, i: usize, th: &ChartTheme) -> Option<AnyElement> {
        let first = data.series.first()?;
        let t = first.points.get(i)?.t;
        let b = self.bounds.get()?;
        let scale = Scale::new(data, plot_bounds(b))?;
        let x = scale.x(t) - f32::from(b.origin.x);
        let width = f32::from(b.size.width);
        let value = |s: &Series| {
            s.points
                .get(i)
                .and_then(|p| p.v)
                .map_or("—".to_string(), |v| format_value(v, data.unit))
        };
        let row = |swatch: Hsla, name: &str, value: String| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().size(px(6.)).rounded_full().bg(swatch))
                .child(label(name.to_string(), th.axis_text))
                .child(div().flex_1().min_w(px(8.)))
                .child(label(value, th.foreground))
        };
        let mut rows = vec![label(readout_time(t, self.timeframe), th.axis_text).mb(px(2.))];
        let mut color = th.series.iter().cycle();
        for s in &data.series {
            rows.push(row(*color.next()?, s.name, value(s)));
        }
        if let Some(band) = &data.band {
            rows.push(row(band_swatch(th), band.name, value(band)));
        }
        let panel = div()
            .absolute()
            .top(px(TOP))
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(8.))
            .py(px(6.))
            .min_w(px(96.))
            .rounded(px(6.))
            .bg(th.readout_bg)
            .border_1()
            .border_color(Hsla { a: 0.14, ..th.grid })
            .shadow_md()
            .children(rows);
        // Beside the crosshair, on whichever side has room.
        Some(if x < width / 2. {
            panel.left(px(x + 10.)).into_any_element()
        } else {
            panel.right(px(width - x + 10.)).into_any_element()
        })
    }
}

impl Render for Chart {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let bounds = self.bounds.clone();
        let root = div()
            .id("chart")
            .relative()
            .w_full()
            .h(CHART_HEIGHT)
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| this.on_move(e, cx)))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.on_leave(cx);
                }
            }));
        let th = ChartTheme::from_theme(cx.theme());
        match self.show() {
            Show::Skeleton => root.child(
                div()
                    .debug_selector(|| "chart-skeleton".into())
                    .size_full()
                    .child(
                        canvas(
                            move |b, _, _| bounds.set(Some(b)),
                            move |b, _, window, _| {
                                let plot = plot_bounds(b);
                                for k in 0..3 {
                                    let y = f32::from(plot.top())
                                        + f32::from(plot.size.height) * k as f32 / 2.;
                                    hline(window, plot, y, th.grid);
                                }
                            },
                        )
                        .size_full(),
                    ),
            ),
            Show::Message(text) => root.child(
                div()
                    .debug_selector({
                        let text = text.clone();
                        move || format!("chart-message:{text}")
                    })
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(th.axis_text)
                    .child(text),
            ),
            Show::Plot(data) => {
                let frame = Frame {
                    data: data.clone(),
                    hover: self.hover,
                    ring: Hsla {
                        a: 1.0,
                        ..th.readout_bg
                    },
                    theme: th.clone(),
                };
                root.child(
                    div()
                        .debug_selector(|| "chart-plot".into())
                        .size_full()
                        .child(
                            canvas(
                                move |b, _, _| bounds.set(Some(b)),
                                move |b, (), window, _| paint_plot(b, frame, window),
                            )
                            .size_full(),
                        ),
                )
                .children(self.axis_labels(&data, &th))
                .when_some(
                    self.hover.and_then(|i| self.readout(&data, i, &th)),
                    |d, r| d.child(r),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext, Entity, Modifiers, Styled, TestAppContext, VisualTestContext, point, size,
    };

    use super::super::series::Series;
    use super::*;

    /// A dark theme with only `style`, over Xorp Dark.
    fn dark_theme(style: &str) -> crate::theme::resolve::Theme {
        use crate::theme::resolve::{resolve, xorp_dark};
        use crate::theme::schema::parse_family;
        let json = format!(
            r#"{{"name":"F","themes":[{{"name":"T","appearance":"dark","style":{style}}}]}}"#
        );
        let mut family = parse_family(&json).unwrap();
        resolve(&family.themes.remove(0), &xorp_dark())
    }

    /// The band's swatch stands apart from series 0's even when the band is
    /// derived from it (no `xorp.chart.band`), and in Xorp Dark it is the
    /// band over the readout.
    #[test]
    fn band_swatch_differs_from_series_zero() {
        let th = ChartTheme::from_theme(&dark_theme(r##"{"accents": ["#ff0000"]}"##));
        assert_eq!(th.band, th.series[0].opacity(0.32), "derived band");
        let swatch = band_swatch(&th);
        assert_ne!(swatch, th.series[0]);
        assert_eq!(swatch, th.readout_bg.blend(th.band));

        let dark = ChartTheme::from_theme(&crate::theme::resolve::xorp_dark());
        let swatch = band_swatch(&dark);
        assert_eq!(swatch, dark.readout_bg.blend(dark.band));
        assert_ne!(swatch, dark.readout_bg);
        assert_ne!(swatch, dark.series[0]);
        assert_eq!(swatch.a, dark.readout_bg.a, "as opaque as the readout");
    }

    fn bounds(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(w), px(h)))
    }

    fn pts(n: usize, f: impl Fn(usize) -> Option<f64>) -> Vec<Point> {
        (0..n)
            .map(|i| Point {
                t: 1_000_000 + i as i64 * 60,
                v: f(i),
            })
            .collect()
    }

    fn one(points: Vec<Point>) -> ChartData {
        ChartData {
            series: vec![Series {
                name: "CPU",
                points,
            }],
            limit: None,
            band: None,
            unit: Unit::Percent,
        }
    }

    /// Hover picks the raw sample nearest the pointer's time, not an index
    /// into the downsampled points.
    #[test]
    fn hover_snaps_to_raw() {
        let points = pts(10_000, |i| Some((i % 7) as f64));
        let i = x_to_index(px(150.), bounds(300., 100.), &points).unwrap();
        // x=150 of 300 is the middle of the time range: sample 4999.5.
        assert!((4999..=5000).contains(&i), "{i}");
        let i = x_to_index(px(0.), bounds(300., 100.), &points).unwrap();
        assert_eq!(i, 0);
        let i = x_to_index(px(300.), bounds(300., 100.), &points).unwrap();
        assert_eq!(i, 9_999);
        // Off either end clamps; nothing to snap to is `None`.
        assert_eq!(x_to_index(px(-20.), bounds(300., 100.), &points), Some(0));
        assert_eq!(x_to_index(px(10.), bounds(300., 100.), &[]), None);
        // An offset plot: x is in the same space as the bounds.
        let shifted = Bounds::new(point(px(100.), px(0.)), size(px(300.), px(100.)));
        assert_eq!(x_to_index(px(100.), shifted, &points), Some(0));
    }

    #[test]
    fn plot_points_breaks_at_gaps() {
        let data = one(pts(100, |i| (!(40..45).contains(&i)).then_some(50.0)));
        let p = plot_points(&data, bounds(400., 100.), 200);
        assert_eq!(p.len(), 1, "one series");
        assert_eq!(p[0].len(), 2, "two segments");
        assert_eq!(p[0][0].len(), 40);
        assert_eq!(p[0][1].len(), 55);
        // Spans the plot's width, left to right, in its bounds.
        assert_eq!(p[0][0][0].0, 0.0);
        assert_eq!(p[0][1].last().unwrap().0, 400.0);
        for seg in &p[0] {
            for &(x, y) in seg {
                assert!((0.0..=400.0).contains(&x));
                assert!((0.0..=100.0).contains(&y));
            }
        }
    }

    /// CPU is a share of the cores: a near-idle node draws low on a 0-100
    /// axis rather than filling the chart.
    #[test]
    fn percent_axis_pinned_to_100() {
        let data = one(pts(10, |_| Some(2.0)));
        assert_eq!(*y_ticks(&data).last().unwrap(), 100.0);
        let p = plot_points(&data, bounds(100., 100.), 50);
        for &(_, y) in &p[0][0] {
            assert!((y - 98.0).abs() < 1e-3, "2% sits near the baseline: {y}");
        }
        let half = one(pts(10, |_| Some(50.0)));
        assert!((plot_points(&half, bounds(100., 100.), 50)[0][0][0].1 - 50.0).abs() < 1e-3);
    }

    #[test]
    fn plot_points_respects_max() {
        let mut data = one(pts(10_000, |i| Some((i % 100) as f64)));
        data.series.push(Series {
            name: "Out",
            points: pts(10_000, |i| Some((i % 50) as f64)),
        });
        let p = plot_points(&data, bounds(300., 100.), 150);
        assert_eq!(p.len(), 2);
        for s in &p {
            let n: usize = s.iter().map(Vec::len).sum();
            assert!(n <= 150, "{n} points");
            assert!(n >= 100, "{n} points");
        }
    }

    /// Two charts side by side, each cached as the app embeds them.
    struct Pair {
        a: Entity<Chart>,
        b: Entity<Chart>,
    }

    impl Render for Pair {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            use gpui::ParentElement;
            div()
                .flex()
                .flex_col()
                .w(px(400.))
                .child(embed(&self.a))
                .child(embed(&self.b))
        }
    }

    fn ready(cx: &mut Context<Chart>) -> Chart {
        let mut c = Chart::new(cx);
        c.set_data(
            Some(one(pts(500, |i| Some((i % 30) as f64)))),
            Timeframe::Hour,
            cx,
        );
        c.set_state(ChartState::Ready, cx);
        c
    }

    #[test]
    fn hover_redraws_only_chart() {
        let mut cx = TestAppContext::single();
        let window = cx.add_window(|_, cx| Pair {
            a: cx.new(ready),
            b: cx.new(ready),
        });
        let pair = window.root(&mut cx).unwrap();
        let (a, b) = pair.read_with(&cx, |p, _| (p.a.clone(), p.b.clone()));
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.run_until_parked();
        let renders =
            |c: &Entity<Chart>, vcx: &mut VisualTestContext| c.read_with(vcx, |c, _| c.renders);
        let (a0, b0) = (renders(&a, &mut vcx), renders(&b, &mut vcx));
        assert!(a0 > 0 && b0 > 0, "both drawn");

        vcx.simulate_mouse_move(point(px(200.), px(70.)), None, Modifiers::none());
        assert!(a.read_with(&vcx, |c, _| c.hover()).is_some(), "a hovered");
        assert!(renders(&a, &mut vcx) > a0, "a redrawn");
        assert_eq!(renders(&b, &mut vcx), b0, "b untouched");
        assert_eq!(b.read_with(&vcx, |c, _| c.hover()), None);

        // Leaving a clears it.
        vcx.simulate_mouse_move(point(px(600.), px(500.)), None, Modifiers::none());
        assert_eq!(a.read_with(&vcx, |c, _| c.hover()), None, "cleared");
    }

    /// A refresh under a still pointer keeps the crosshair at the pointer's
    /// position, not at the old index.
    #[test]
    fn hover_follows_pointer_on_refresh() {
        let mut cx = TestAppContext::single();
        let window = cx.add_window(|_, cx| ready(cx));
        let chart = window.root(&mut cx).unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.run_until_parked();
        vcx.simulate_mouse_move(point(px(200.), px(70.)), None, Modifiers::none());
        let before = chart.read_with(&vcx, |c, _| c.hover()).unwrap();
        // The window grows: twice the samples over the same span.
        chart.update(&mut vcx, |c, cx| {
            let mut d = one(pts(1_000, |i| Some((i % 30) as f64)));
            for (i, p) in d.series[0].points.iter_mut().enumerate() {
                p.t = 1_000_000 + i as i64 * 30;
            }
            c.set_data(Some(d), Timeframe::Hour, cx);
        });
        let after = chart.read_with(&vcx, |c, _| c.hover()).unwrap();
        assert!(
            after.abs_diff(before * 2) <= 2,
            "same place: {before} -> {after}"
        );
        // Leaving clears the pointer; a refresh then shows nothing.
        vcx.simulate_mouse_move(point(px(900.), px(900.)), None, Modifiers::none());
        chart.update(&mut vcx, |c, cx| {
            c.set_data(Some(one(pts(10, |_| Some(1.0)))), Timeframe::Hour, cx)
        });
        assert_eq!(chart.read_with(&vcx, |c, _| c.hover()), None);
    }

    #[test]
    fn states_render() {
        let mut cx = TestAppContext::single();
        let window = cx.add_window(|_, cx| Chart::new(cx));
        let chart = window.root(&mut cx).unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), &cx);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("chart-skeleton").is_some(), "loading");

        chart.update(&mut vcx, |c, cx| {
            c.set_data(Some(one(pts(3, |_| None))), Timeframe::Day, cx);
            c.set_state(ChartState::Ready, cx);
        });
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("chart-message:No data for this range.")
                .is_some(),
            "all gaps is empty"
        );

        chart.update(&mut vcx, |c, cx| c.set_state(ChartState::Empty, cx));
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("chart-message:No data for this range.")
                .is_some()
        );

        chart.update(&mut vcx, |c, cx| {
            c.set_state(ChartState::Error("Permission check failed".into()), cx)
        });
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("chart-message:Permission check failed")
                .is_some(),
            "error"
        );
        assert!(vcx.debug_bounds("chart-skeleton").is_none());

        chart.update(&mut vcx, |c, cx| {
            c.set_data(Some(one(pts(3, |i| Some(i as f64)))), Timeframe::Day, cx);
            c.set_state(ChartState::Ready, cx);
        });
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("chart-plot").is_some(), "drawn");
        assert!(
            vcx.debug_bounds("chart-message:Permission check failed")
                .is_none()
        );
    }
}
