use xorp_tmux::{LayoutNode, PaneId, Rect, parse_layout};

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
    assert_eq!(d[0].before, PaneId(79));
    assert_eq!(d[0].before_size, 79);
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
    assert!(d[0].vertical && d[0].at == 40 && d[0].before == PaneId(0));
    assert!(!d[1].vertical && d[1].at == 12 && d[1].from == 41 && d[1].to == 80);
    assert_eq!(d[1].before, PaneId(1));
    assert_eq!((d[0].before_size, d[1].before_size), (40, 12));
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
fn divider_before_is_first_touching_pane() {
    let l = parse_layout("10x10,0,0{4x10,0,0[4x5,0,0,1,4x5,0,5,2],5x10,5,0,3}").unwrap();
    let d = l.dividers();
    // Outer vertical divider, plus the inner column's horizontal one.
    assert_eq!(d.len(), 2);
    assert!(d[0].vertical);
    assert_eq!((d[0].at, d[0].before), (4, PaneId(1)));

    // First pane in layout order (1) does not touch the gap at x=4; pane 2 does.
    let l = parse_layout("10x10,0,0{4x10,0,0{2x10,0,0,1,1x10,3,0,2},5x10,5,0,3}").unwrap();
    let d = l.dividers();
    assert_eq!(d.len(), 2);
    assert_eq!((d[0].at, d[0].before), (4, PaneId(2)));
    assert_eq!((d[1].at, d[1].before), (2, PaneId(1)));
}
