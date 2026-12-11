use xorp_terminal::{GridPoint, SelectionKind, TermSize, TerminalModel};

fn model(cols: u16, rows: u16) -> TerminalModel {
    TerminalModel::new(TermSize { cols, rows }, 1000)
}

fn gp(col: u16, row: i32) -> GridPoint {
    GridPoint { col, row }
}

fn write_lines(m: &mut TerminalModel, n: usize) {
    for i in 0..n {
        m.advance(format!("line{i}\r\n").as_bytes());
    }
}

#[test]
fn scrollback_keeps_history() {
    let mut m = model(10, 3);
    write_lines(&mut m, 10);
    m.scroll_lines(5);
    let s = m.snapshot();
    assert_eq!(s.display_offset, 5);
    let top: String = s.rows[0].iter().map(|c| c.ch).collect();
    assert!(top.starts_with("line"), "{top:?}");
    assert_ne!(top.trim_end(), "line9");
    m.scroll_to_bottom();
    assert_eq!(m.snapshot().display_offset, 0);
}

#[test]
fn clear_scrollback_drops_history_keeps_screen() {
    let mut m = model(10, 3);
    write_lines(&mut m, 10);
    m.scroll_lines(5);
    m.start_selection(gp(0, -2), SelectionKind::Line);
    m.clear_scrollback();
    assert_eq!(m.snapshot().display_offset, 0);
    assert_eq!(m.line_text(-1), "");
    assert_eq!(m.line_text(1), "line9");
    assert_eq!(m.selection_text(), None);
    m.scroll_lines(5);
    assert_eq!(m.snapshot().display_offset, 0);
}

#[test]
fn selection_copies_text_across_lines() {
    let mut m = model(10, 3);
    m.advance(b"hello\r\nworld");
    m.start_selection(gp(0, 0), SelectionKind::Simple);
    m.extend_selection(gp(4, 1));
    assert_eq!(m.selection_text(), Some("hello\nworld".to_string()));
}

#[test]
fn word_selection() {
    let mut m = model(20, 3);
    m.advance(b"foo bar-baz qux");
    m.start_selection(gp(5, 0), SelectionKind::Word);
    assert_eq!(m.selection_text(), Some("bar-baz".to_string()));
}

#[test]
fn line_selection() {
    let mut m = model(20, 3);
    m.advance(b"foo bar\r\nxyz");
    m.start_selection(gp(2, 0), SelectionKind::Line);
    assert_eq!(m.selection_text(), Some("foo bar\n".to_string()));
}

#[test]
fn wide_char_copied_once() {
    let mut m = model(10, 3);
    m.advance("a界b".as_bytes());
    m.start_selection(gp(0, 0), SelectionKind::Simple);
    m.extend_selection(gp(3, 0));
    assert_eq!(m.selection_text(), Some("a界b".to_string()));
}

#[test]
fn selection_survives_new_output() {
    let mut m = model(10, 3);
    m.advance(b"hello");
    m.start_selection(gp(0, 0), SelectionKind::Simple);
    m.extend_selection(gp(4, 0));
    m.advance(b"\r\none\r\ntwo\r\n");
    assert_eq!(m.selection_text(), Some("hello".to_string()));
}

#[test]
fn snapshot_marks_selected_cells_and_clear_removes_them() {
    let mut m = model(10, 3);
    m.advance(b"hello");
    m.start_selection(gp(1, 0), SelectionKind::Simple);
    m.extend_selection(gp(3, 0));
    let s = m.snapshot();
    let sel: Vec<bool> = s.rows[0].iter().take(5).map(|c| c.selected).collect();
    assert_eq!(sel, [false, true, true, true, false]);
    m.clear_selection();
    assert_eq!(m.selection_text(), None);
    assert!(m.snapshot().rows[0].iter().all(|c| !c.selected));
}

#[test]
fn backward_drag_same_row() {
    let mut m = model(20, 3);
    m.advance(b"hello world");
    m.start_selection(gp(4, 0), SelectionKind::Simple);
    m.extend_selection(gp(0, 0));
    assert_eq!(m.selection_text(), Some("hello".to_string()));
}

#[test]
fn backward_drag_across_rows() {
    let mut m = model(10, 3);
    m.advance(b"hello\r\nworld");
    m.start_selection(gp(4, 1), SelectionKind::Simple);
    m.extend_selection(gp(0, 0));
    assert_eq!(m.selection_text(), Some("hello\nworld".to_string()));
}

#[test]
fn backward_drag_ending_on_wide_char() {
    let mut m = model(10, 3);
    m.advance("a界b".as_bytes());
    m.start_selection(gp(3, 0), SelectionKind::Simple);
    m.extend_selection(gp(1, 0));
    assert_eq!(m.selection_text(), Some("界b".to_string()));
}

#[test]
fn forward_then_backward_past_anchor() {
    let mut m = model(20, 3);
    m.advance(b"hello world");
    m.start_selection(gp(4, 0), SelectionKind::Simple);
    m.extend_selection(gp(8, 0));
    assert_eq!(m.selection_text(), Some("o wor".to_string()));
    m.extend_selection(gp(1, 0));
    assert_eq!(m.selection_text(), Some("ello".to_string()));
    m.extend_selection(gp(4, 0));
    assert_eq!(m.selection_text(), Some("o".to_string()));
}

#[test]
fn backward_word_selection_covers_both_words() {
    let mut m = model(20, 3);
    m.advance(b"foo bar baz");
    m.start_selection(gp(9, 0), SelectionKind::Word);
    m.extend_selection(gp(5, 0));
    assert_eq!(m.selection_text(), Some("bar baz".to_string()));
}

#[test]
fn backward_line_selection_covers_both_lines() {
    let mut m = model(10, 3);
    m.advance(b"one\r\ntwo");
    m.start_selection(gp(1, 1), SelectionKind::Line);
    m.extend_selection(gp(2, 0));
    assert_eq!(m.selection_text(), Some("one\ntwo\n".to_string()));
}

#[test]
fn backward_drag_after_output_scrolls_anchor() {
    let mut m = model(10, 3);
    m.advance(b"hello");
    m.start_selection(gp(4, 0), SelectionKind::Simple);
    m.advance(b"\r\none\r\ntwo\r\nsix");
    // "hello" is now row -1; the anchor moved with it.
    m.extend_selection(gp(1, -1));
    assert_eq!(m.selection_text(), Some("ello".to_string()));
}
