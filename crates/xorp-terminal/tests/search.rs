use xorp_terminal::{TermSize, TerminalModel};

fn model(cols: u16, rows: u16) -> TerminalModel {
    TerminalModel::new(TermSize { cols, rows }, 1000)
}

fn ten_lines() -> TerminalModel {
    let mut m = model(10, 3);
    for i in 0..10 {
        if i == 2 || i == 8 {
            m.advance(format!("err{i}\r\n").as_bytes());
        } else {
            m.advance(format!("ok{i}\r\n").as_bytes());
        }
    }
    m
}

#[test]
fn search_finds_matches_in_scrollback() {
    let mut m = ten_lines();
    let r = m.search("err");
    assert_eq!(r.len(), 2);
    assert!(r[0].start.row < r[1].start.row, "oldest first");
    assert_eq!(r[0].start.col, 0);
    assert_eq!(r[0].end.col, 2);
    assert_eq!(r[0].start.row, r[0].end.row);
}

#[test]
fn search_smart_case() {
    let mut m = ten_lines();
    assert!(m.search("Err").is_empty());
    assert_eq!(m.search("ERR").len(), 0);
    let mut m2 = model(10, 3);
    m2.advance(b"ERR");
    assert_eq!(m2.search("err").len(), 1);
}

#[test]
fn search_is_literal() {
    let mut m = model(10, 3);
    m.advance(b"a.b axb");
    assert_eq!(m.search("a.b").len(), 1);
    assert!(m.search("").is_empty());
}

#[test]
fn reveal_scrolls_match_into_view() {
    let mut m = ten_lines();
    let r = m.search("err");
    m.reveal(&r[0]);
    let s = m.snapshot();
    assert!(s.display_offset > 0);
    let text: String = s.rows.iter().flatten().map(|c| c.ch).collect();
    assert!(text.contains("err2"), "{text:?}");
    // Revealing a match on the live screen returns to the bottom.
    m.reveal(&r[1]);
    let text: String = m.snapshot().rows.iter().flatten().map(|c| c.ch).collect();
    assert!(text.contains("err8"));
}
