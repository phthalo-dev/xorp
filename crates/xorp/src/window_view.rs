//! A tmux window as native splits: geometry from the tmux layout (cells
//! times cell metrics), neighbor lookup for ⌘⌥arrows and divider drags.
//! The app never computes a split itself; it only draws tmux's.

use std::time::{Duration, Instant};

use gpui::{Bounds, Pixels, Point, point, px, size};
use xorp_tmux::{Divider, LayoutNode, PaneId, Rect};

use crate::terminal::CellMetrics;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Each pane's bounds: its cell rect scaled by `cell`, offset by `origin`.
pub fn pane_bounds(
    layout: &LayoutNode,
    origin: Point<Pixels>,
    cell: CellMetrics,
) -> Vec<(PaneId, Bounds<Pixels>)> {
    layout
        .panes()
        .into_iter()
        .map(|(pane, r)| (pane, cell_bounds(r, origin, cell)))
        .collect()
}

/// `r` in pixels, offset by `origin`.
pub fn cell_bounds(r: Rect, origin: Point<Pixels>, cell: CellMetrics) -> Bounds<Pixels> {
    Bounds::new(
        point(
            origin.x + cell.width * f32::from(r.x),
            origin.y + cell.height * f32::from(r.y),
        ),
        size(
            cell.width * f32::from(r.width),
            cell.height * f32::from(r.height),
        ),
    )
}

/// The 1-cell gap tmux leaves for `divider`.
pub fn divider_rect(divider: &Divider) -> Rect {
    let len = divider.to.saturating_sub(divider.from);
    if divider.vertical {
        Rect {
            x: divider.at,
            y: divider.from,
            width: 1,
            height: len,
        }
    } else {
        Rect {
            x: divider.from,
            y: divider.at,
            width: len,
            height: 1,
        }
    }
}

/// `[start, end)` of `r` along x (`horizontal`) or y.
fn span(r: Rect, horizontal: bool) -> (i32, i32) {
    if horizontal {
        (i32::from(r.x), i32::from(r.x) + i32::from(r.width))
    } else {
        (i32::from(r.y), i32::from(r.y) + i32::from(r.height))
    }
}

/// How far `a` and `b` overlap along an axis (negative: the gap between).
fn overlap(a: (i32, i32), b: (i32, i32)) -> i32 {
    a.1.min(b.1) - a.0.max(b.0)
}

/// The pane adjacent to `from` in `dir`: the nearest one past `from`'s edge
/// whose span overlaps `from`'s along the other axis, the one overlapping
/// most on a tie. `None` at the window's edge.
pub fn neighbor(layout: &LayoutNode, from: PaneId, dir: Direction) -> Option<PaneId> {
    let panes = layout.panes();
    let &(_, cur) = panes.iter().find(|(p, _)| *p == from)?;
    // `main`: the axis we move along; `cross`: the one spans must share.
    let main_x = matches!(dir, Direction::Left | Direction::Right);
    let forward = matches!(dir, Direction::Right | Direction::Down);
    let (c0, c1) = span(cur, main_x);
    let cross = span(cur, !main_x);
    panes
        .iter()
        .filter(|(p, _)| *p != from)
        .filter_map(|&(p, r)| {
            let (s0, s1) = span(r, main_x);
            let distance = if forward { s0 - c1 } else { c0 - s1 };
            let shared = overlap(cross, span(r, !main_x));
            (distance >= 0 && shared > 0).then_some((distance, -shared, p))
        })
        // Layout order breaks ties: `min_by_key` keeps the first.
        .min_by_key(|&(distance, shared, _)| (distance, shared))
        .map(|(_, _, p)| p)
}

/// The new size of `divider.before` after dragging the divider by
/// `delta_px` (along x for a vertical divider, y for a horizontal one),
/// rounded to whole cells and at least 1.
pub fn drag_to_cells(divider: &Divider, delta_px: Pixels, cell: CellMetrics) -> u16 {
    let unit = if divider.vertical {
        cell.width
    } else {
        cell.height
    };
    let cells = if unit > px(0.) {
        (delta_px / unit).round()
    } else {
        0.
    };
    let size = f64::from(divider.before_size) + f64::from(cells);
    size.clamp(1., f64::from(u16::MAX)) as u16
}

/// The pane in `candidates` closest to `rect` (a closed pane's last rect),
/// for focus to fall back to. Nearest by gap, then by overlap, then layout
/// order.
pub fn closest_pane(rect: Rect, candidates: &[(PaneId, Rect)]) -> Option<PaneId> {
    candidates
        .iter()
        .map(|&(p, r)| {
            let ox = overlap(span(rect, true), span(r, true));
            let oy = overlap(span(rect, false), span(r, false));
            let gap = (-ox).max(0) + (-oy).max(0);
            (gap, -(ox.max(0) + oy.max(0)), p)
        })
        .min_by_key(|&(gap, shared, _)| (gap, shared))
        .map(|(_, _, p)| p)
}

/// Least time between two `resize-pane` commands while dragging.
pub const RESIZE_INTERVAL: Duration = Duration::from_millis(50);

/// Paces a divider drag's `resize-pane` commands: at most one per
/// [`RESIZE_INTERVAL`] while moving, and the final size on release.
#[derive(Debug, Default)]
pub struct ResizeThrottle {
    last: Option<(Instant, u16)>,
}

impl ResizeThrottle {
    /// The size to send now for a move to `cells`, if any.
    pub fn on_move(&mut self, now: Instant, cells: u16) -> Option<u16> {
        match self.last {
            Some((_, sent)) if sent == cells => None,
            Some((at, _)) if now.saturating_duration_since(at) < RESIZE_INTERVAL => None,
            _ => {
                self.last = Some((now, cells));
                Some(cells)
            }
        }
    }

    /// The size to send on release, unless it was the last one sent.
    pub fn on_release(&mut self, now: Instant, cells: u16) -> Option<u16> {
        match self.last {
            Some((_, sent)) if sent == cells => None,
            _ => {
                self.last = Some((now, cells));
                Some(cells)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xorp_tmux::parse_layout;

    const CELL: CellMetrics = CellMetrics {
        width: px(8.),
        height: px(16.),
    };

    /// `0` on the left, full height; `1` top right (13 rows), `2` bottom
    /// right (10 rows).
    fn three() -> LayoutNode {
        parse_layout("80x24,0,0{40x24,0,0,0,39x24,41,0[39x13,41,0,1,39x10,41,14,2]}").unwrap()
    }

    #[test]
    fn pane_bounds_scale_cells() {
        let b = pane_bounds(&three(), point(px(10.), px(20.)), CELL);
        assert_eq!(
            b,
            vec![
                (
                    PaneId(0),
                    Bounds::new(point(px(10.), px(20.)), size(px(320.), px(384.)))
                ),
                (
                    PaneId(1),
                    Bounds::new(point(px(338.), px(20.)), size(px(312.), px(208.)))
                ),
                (
                    PaneId(2),
                    Bounds::new(point(px(338.), px(244.)), size(px(312.), px(160.)))
                ),
            ]
        );
    }

    #[test]
    fn divider_rect_is_the_gap() {
        let d = three().dividers();
        assert_eq!(
            d.iter().map(divider_rect).collect::<Vec<_>>(),
            vec![
                Rect {
                    x: 40,
                    y: 0,
                    width: 1,
                    height: 24
                },
                Rect {
                    x: 41,
                    y: 13,
                    width: 39,
                    height: 1
                },
            ]
        );
    }

    #[test]
    fn neighbor_picks_most_overlap() {
        let l = three();
        // Both right panes touch 0; 1 overlaps it over 13 rows, 2 over 10.
        assert_eq!(neighbor(&l, PaneId(0), Direction::Right), Some(PaneId(1)));
        assert_eq!(neighbor(&l, PaneId(2), Direction::Left), Some(PaneId(0)));
        assert_eq!(neighbor(&l, PaneId(1), Direction::Down), Some(PaneId(2)));
        assert_eq!(neighbor(&l, PaneId(2), Direction::Up), Some(PaneId(1)));
        // Nearest wins over overlap: 0 | 1 | 2 side by side.
        let row = parse_layout("80x24,0,0{26x24,0,0,0,26x24,27,0,1,26x24,54,0,2}").unwrap();
        assert_eq!(neighbor(&row, PaneId(0), Direction::Right), Some(PaneId(1)));
        assert_eq!(neighbor(&row, PaneId(2), Direction::Left), Some(PaneId(1)));
    }

    #[test]
    fn neighbor_none_at_edge() {
        let l = three();
        assert_eq!(neighbor(&l, PaneId(0), Direction::Left), None);
        assert_eq!(neighbor(&l, PaneId(0), Direction::Up), None);
        assert_eq!(neighbor(&l, PaneId(0), Direction::Down), None);
        assert_eq!(neighbor(&l, PaneId(1), Direction::Right), None);
        assert_eq!(neighbor(&l, PaneId(1), Direction::Up), None);
        assert_eq!(neighbor(&l, PaneId(2), Direction::Down), None);
        let one = parse_layout("80x24,0,0,5").unwrap();
        assert_eq!(neighbor(&one, PaneId(5), Direction::Right), None);
        assert_eq!(neighbor(&one, PaneId(9), Direction::Right), None);
    }

    #[test]
    fn drag_rounds_to_cells_and_clamps_min_1() {
        let d = three().dividers();
        let (v, h) = (&d[0], &d[1]);
        assert!(v.vertical && v.before == PaneId(0) && v.before_size == 40);
        assert!(!h.vertical && h.before == PaneId(1) && h.before_size == 13);
        assert_eq!(drag_to_cells(v, px(0.), CELL), 40);
        assert_eq!(drag_to_cells(v, px(3.9), CELL), 40);
        assert_eq!(drag_to_cells(v, px(4.1), CELL), 41);
        assert_eq!(drag_to_cells(v, px(-20.), CELL), 37);
        assert_eq!(drag_to_cells(h, px(17.), CELL), 14);
        assert_eq!(drag_to_cells(h, px(-25.), CELL), 11);
        assert_eq!(drag_to_cells(v, px(-10_000.), CELL), 1);
        assert_eq!(drag_to_cells(h, px(-208.), CELL), 1);
        assert_eq!(drag_to_cells(v, px(1e9), CELL), u16::MAX);
    }

    #[test]
    fn closest_pane_prefers_the_one_that_took_the_space() {
        let l = three();
        let gone = l.panes()[2].1;
        // tmux already gave 2's rows to 1.
        let after = parse_layout("80x24,0,0{40x24,0,0,0,39x24,41,0,1}").unwrap();
        assert_eq!(closest_pane(gone, &after.panes()), Some(PaneId(1)));
        // Not yet relaid out: 1 is 1 row away, 0 is 1 column away and
        // overlaps 10 rows; 1 overlaps 39 columns.
        let before: Vec<_> = l.panes().into_iter().take(2).collect();
        assert_eq!(closest_pane(gone, &before), Some(PaneId(1)));
        assert_eq!(closest_pane(gone, &[]), None);
    }

    #[test]
    fn throttle_sends_at_most_every_50ms_and_the_final_size() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut t = ResizeThrottle::default();
        assert_eq!(t.on_move(ms(0), 41), Some(41));
        assert_eq!(t.on_move(ms(10), 42), None);
        assert_eq!(t.on_move(ms(49), 43), None);
        assert_eq!(t.on_move(ms(50), 43), Some(43));
        assert_eq!(t.on_move(ms(200), 43), None, "unchanged");
        assert_eq!(t.on_move(ms(201), 44), Some(44));
        assert_eq!(t.on_move(ms(210), 45), None);
        assert_eq!(t.on_release(ms(220), 45), Some(45));
        let mut t = ResizeThrottle::default();
        assert_eq!(t.on_move(ms(0), 41), Some(41));
        assert_eq!(t.on_release(ms(5), 41), None, "already sent");
        let mut t = ResizeThrottle::default();
        assert_eq!(t.on_release(ms(0), 40), Some(40));
    }
}
