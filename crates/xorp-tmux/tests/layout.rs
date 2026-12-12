use xorp_tmux::{LayoutNode, PaneId, Rect, ResizeTarget, parse_layout};

fn r(x: u16, y: u16, width: u16, height: u16) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn single_pane() {
    assert_eq!(
        parse_layout("b25d,80x24,0,0,0").unwrap(),
        LayoutNode::Pane {
            pane: PaneId(0),
            rect: r(0, 0, 80, 24)
        }
    );
}

#[test]
fn missing_checksum_ok() {
    assert_eq!(
        parse_layout("80x24,0,0,3").unwrap().panes(),
        vec![(PaneId(3), r(0, 0, 80, 24))]
    );
}

#[test]
fn horizontal_split() {
    let l = parse_layout("bb62,159x48,0,0{79x48,0,0,79,79x48,80,0,80}").unwrap();
    assert!(matches!(&l, LayoutNode::Row { children, .. } if children.len() == 2));
    assert_eq!(l.size(), (159, 48));
    let d = l.dividers();
    assert_eq!(d.len(), 1);
    assert!(d[0].vertical);
    assert_eq!((d[0].at, d[0].from, d[0].to), (79, 0, 48));
    assert_eq!(d[0].resize, Some(before(79, 79)));
}

fn before(pane: u32, current: u16) -> ResizeTarget {
    ResizeTarget {
        pane: PaneId(pane),
        current,
        after: false,
    }
}

fn after(pane: u32, current: u16) -> ResizeTarget {
    ResizeTarget {
        pane: PaneId(pane),
        current,
        after: true,
    }
}

#[test]
fn nested() {
    let fixture = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/split.txt"
    ))
    .unwrap();
    let line = fixture
        .lines()
        .find(|l| l.contains("[39x12"))
        .expect("nested layout in fixture");
    let s = line.split_whitespace().nth(2).unwrap();
    let l = parse_layout(s).unwrap();
    assert_eq!(
        l.panes(),
        vec![
            (PaneId(0), r(0, 0, 40, 24)),
            (PaneId(1), r(41, 0, 39, 12)),
            (PaneId(2), r(41, 13, 39, 11)),
        ]
    );
    let d = l.dividers();
    assert_eq!(d.len(), 2);
    assert!(d[0].vertical && d[0].at == 40);
    assert_eq!(d[0].resize, Some(before(0, 40)));
    assert!(!d[1].vertical && d[1].at == 12 && d[1].from == 41 && d[1].to == 80);
    assert_eq!(d[1].resize, Some(before(1, 12)));
}

#[test]
fn rejects_garbage() {
    for s in [
        "",
        "garbage",
        "80x24",
        "80x24,0,0{",
        "80x24,0,0{1x1,0,0,1",
        "80x24,0,0,0 x",
        "80x24,0,0[]",
        "99999x24,0,0,0",
    ] {
        assert!(parse_layout(s).is_err(), "{s:?}");
    }
}

#[test]
fn panes_in_order() {
    let l = parse_layout("0000,10x10,0,0[10x5,0,0{4x5,0,0,7,5x5,5,0,3},10x4,0,6,9]").unwrap();
    let ids: Vec<u32> = l.panes().iter().map(|(p, _)| p.0).collect();
    assert_eq!(ids, vec![7, 3, 9]);
}

#[test]
fn rejects_overflowing_rect() {
    for s in [
        "10x10,0,0{65535x1,65535,0,1,1x1,0,0,2}",
        "65535x1,65535,0,1",
        "1x65535,0,65535,1",
    ] {
        assert!(parse_layout(s).is_err(), "{s:?}");
    }
}

#[test]
fn divider_targets_a_pane_in_the_cell_before() {
    // {[1,2],3}: any pane of the column resizes it; its width is the cell's.
    let l = parse_layout("10x10,0,0{4x10,0,0[4x5,0,0,1,4x5,0,5,2],5x10,5,0,3}").unwrap();
    let d = l.dividers();
    // Outer vertical divider, plus the inner column's horizontal one.
    assert_eq!(d.len(), 2);
    assert!(d[0].vertical);
    assert_eq!((d[0].at, d[0].resize), (4, Some(before(1, 4))));
    assert_eq!((d[1].at, d[1].resize), (5, Some(before(1, 5))));
}

/// Checked against tmux 3.8a: in `{{A,B},C}`, `resize-pane -t A|B -x`
/// moves the inner border and `-t C -x N` makes C N wide (the outer one).
/// `real_tmux::nested_divider_targets_move_their_border` drives it live.
#[test]
fn nested_same_axis_divider_targets_the_cell_after() {
    let l = parse_layout("10x10,0,0{4x10,0,0{2x10,0,0,1,1x10,3,0,2},5x10,5,0,3}").unwrap();
    let d = l.dividers();
    assert_eq!(d.len(), 2);
    assert_eq!((d[0].at, d[0].resize), (4, Some(after(3, 5))));
    assert_eq!((d[1].at, d[1].resize), (2, Some(before(1, 2))));

    // Same-axis splits on both sides: no single pane moves the outer border.
    let l =
        parse_layout("11x10,0,0{5x10,0,0{2x10,0,0,1,2x10,3,0,2},5x10,6,0{2x10,6,0,3,2x10,9,0,4}}")
            .unwrap();
    let d = l.dividers();
    assert_eq!(d.len(), 3);
    assert_eq!((d[0].at, d[0].resize), (5, None));
    assert_eq!(d[1].resize, Some(before(1, 2)));
    assert_eq!(d[2].resize, Some(before(3, 2)));

    // A middle child that is a same-axis split: the cell after is not last.
    let l =
        parse_layout("14x10,0,0{4x10,0,0{2x10,0,0,1,1x10,3,0,2},4x10,5,0,3,4x10,10,0,4}").unwrap();
    let d = l.dividers();
    assert_eq!((d[0].at, d[0].resize), (4, None));
    assert_eq!((d[1].at, d[1].resize), (9, Some(before(3, 4))));
}
