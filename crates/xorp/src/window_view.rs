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

/// The size to send for the divider's resize target (see
/// [`xorp_tmux::ResizeTarget`]) after dragging the divider by `delta_px`
/// (along x for a vertical divider, y for a horizontal one): rounded to
/// whole cells, at least 1. `None` if no pane can move the divider.
pub fn drag_to_cells(divider: &Divider, delta_px: Pixels, cell: CellMetrics) -> Option<u16> {
    let target = divider.resize?;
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
    let moved = if target.after { -cells } else { cells };
    let size = f64::from(target.current) + f64::from(moved);
    Some(size.clamp(1., f64::from(u16::MAX)) as u16)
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
/// [`RESIZE_INTERVAL`] while moving. A size held back is sent once the
/// interval is up ([`ResizeThrottle::flush`], on a timer) or on release.
/// Never sends the size tmux already has, so a click without a drag sends
/// nothing (and cannot undo another client's resize).
#[derive(Debug)]
pub struct ResizeThrottle {
    /// The size tmux has, or will once the last command lands.
    sent: u16,
    last_sent_at: Option<Instant>,
    pending: Option<u16>,
}

impl ResizeThrottle {
    /// For a target whose size is `current` now.
    pub fn new(current: u16) -> Self {
        Self {
            sent: current,
            last_sent_at: None,
            pending: None,
        }
    }

    /// The size to send now for a move to `cells`, if any; else it may be
    /// held back for [`ResizeThrottle::flush`].
    pub fn on_move(&mut self, now: Instant, cells: u16) -> Option<u16> {
        if cells == self.sent {
            self.pending = None;
            return None;
        }
        if self.due_in(now) > Duration::ZERO {
            self.pending = Some(cells);
            return None;
        }
        self.send(now, cells)
    }

    /// How long until the held-back size may go, if one is held back.
    pub fn pending_due_in(&self, now: Instant) -> Option<Duration> {
        self.pending.map(|_| self.due_in(now))
    }

    /// The held-back size, once its interval is up.
    pub fn flush(&mut self, now: Instant) -> Option<u16> {
        let cells = self.pending?;
        if self.due_in(now) > Duration::ZERO {
            return None;
        }
        self.send(now, cells)
    }

    /// The size to send on release, unless tmux has it already.
    pub fn on_release(&mut self, now: Instant, cells: u16) -> Option<u16> {
        self.pending = None;
        (cells != self.sent)
            .then(|| self.send(now, cells))
            .flatten()
    }

    fn due_in(&self, now: Instant) -> Duration {
        self.last_sent_at.map_or(Duration::ZERO, |at| {
            RESIZE_INTERVAL.saturating_sub(now.saturating_duration_since(at))
        })
    }

    fn send(&mut self, now: Instant, cells: u16) -> Option<u16> {
        self.sent = cells;
        self.last_sent_at = Some(now);
        self.pending = None;
        Some(cells)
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
        // Nearest wins even with less overlap: right of 0 (rows 0-11), 3 is
        // 1 column away overlapping 8 rows, 2 is 21 away overlapping 12.
        let l = parse_layout(
            "80x24,0,0{20x24,0,0[20x12,0,0,0,20x11,0,13,4],19x24,21,0[19x3,21,0,1,19x20,21,4,3],39x24,41,0,2}",
        )
        .unwrap();
        assert_eq!(neighbor(&l, PaneId(0), Direction::Right), Some(PaneId(3)));
        assert_eq!(neighbor(&l, PaneId(3), Direction::Left), Some(PaneId(4)));
        assert_eq!(neighbor(&l, PaneId(1), Direction::Right), Some(PaneId(2)));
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
        let (tv, th) = (v.resize.unwrap(), h.resize.unwrap());
        assert!(v.vertical && tv.pane == PaneId(0) && tv.current == 40 && !tv.after);
        assert!(!h.vertical && th.pane == PaneId(1) && th.current == 13 && !th.after);
        let drag = |d, px_| drag_to_cells(d, px_, CELL).unwrap();
        assert_eq!(drag(v, px(0.)), 40);
        assert_eq!(drag(v, px(3.9)), 40);
        assert_eq!(drag(v, px(4.1)), 41);
        assert_eq!(drag(v, px(-20.)), 37);
        assert_eq!(drag(h, px(17.)), 14);
        assert_eq!(drag(h, px(-25.)), 11);
        assert_eq!(drag(v, px(-10_000.)), 1);
        assert_eq!(drag(h, px(-208.)), 1);
        assert_eq!(drag(v, px(1e9)), u16::MAX);
    }

    #[test]
    fn drag_through_the_cell_after_runs_backwards() {
        // {{0,3},1}: the outer divider is moved by sizing 1 (after it).
        let l =
            parse_layout("80x24,0,0{40x24,0,0{20x24,0,0,0,19x24,21,0,3},39x24,41,0,1}").unwrap();
        let outer = l.dividers()[0];
        assert_eq!(
            outer.resize.map(|t| (t.pane, t.after)),
            Some((PaneId(1), true))
        );
        assert_eq!(drag_to_cells(&outer, px(0.), CELL), Some(39));
        assert_eq!(drag_to_cells(&outer, px(16.), CELL), Some(37));
        assert_eq!(drag_to_cells(&outer, px(-24.), CELL), Some(42));
        let none = parse_layout(
            "11x10,0,0{5x10,0,0{2x10,0,0,1,2x10,3,0,2},5x10,6,0{2x10,6,0,3,2x10,9,0,4}}",
        )
        .unwrap()
        .dividers()[0];
        assert_eq!(drag_to_cells(&none, px(16.), CELL), None);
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
        let mut t = ResizeThrottle::new(40);
        assert_eq!(t.on_move(ms(0), 41), Some(41));
        assert_eq!(t.on_move(ms(10), 42), None);
        assert_eq!(t.on_move(ms(49), 43), None);
        assert_eq!(t.on_move(ms(50), 43), Some(43));
        assert_eq!(t.on_move(ms(200), 43), None, "unchanged");
        assert_eq!(t.on_move(ms(201), 44), Some(44));
        assert_eq!(t.on_move(ms(210), 45), None);
        assert_eq!(t.on_release(ms(220), 45), Some(45));
        let mut t = ResizeThrottle::new(40);
        assert_eq!(t.on_move(ms(0), 41), Some(41));
        assert_eq!(t.on_release(ms(5), 41), None, "already sent");
        assert_eq!(t.on_release(ms(6), 40), Some(40), "dragged back");
    }

    #[test]
    fn throttle_click_without_drag_sends_nothing() {
        let t0 = Instant::now();
        let mut t = ResizeThrottle::new(40);
        assert_eq!(t.on_move(t0, 40), None);
        assert_eq!(t.on_release(t0, 40), None);
    }

    #[test]
    fn throttle_flushes_the_held_back_size_after_the_interval() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut t = ResizeThrottle::new(40);
        assert_eq!(t.pending_due_in(ms(0)), None);
        assert_eq!(t.on_move(ms(0), 41), Some(41));
        assert_eq!(t.on_move(ms(20), 44), None);
        assert_eq!(t.pending_due_in(ms(20)), Some(Duration::from_millis(30)));
        assert_eq!(t.flush(ms(49)), None, "too early");
        assert_eq!(t.flush(ms(50)), Some(44));
        assert_eq!(t.pending_due_in(ms(50)), None);
        assert_eq!(t.flush(ms(200)), None, "nothing held back");
        // Moving back to the size tmux has drops the held-back one.
        assert_eq!(t.on_move(ms(60), 45), None);
        assert_eq!(t.on_move(ms(70), 44), None);
        assert_eq!(t.flush(ms(200)), None);
        assert_eq!(t.on_release(ms(210), 44), None);
    }
}
