use xorp_terminal::{TermSize, TerminalModel, url_at};

fn url(line: &str, col: usize) -> Option<String> {
    url_at(line, col).map(|(_, u)| u)
}

#[test]
fn detects_url_under_cursor() {
    let line = "see https://pve1:8006/#v1 now";
    let (range, u) = url_at(line, 8).unwrap();
    assert_eq!(u, "https://pve1:8006/#v1");
    assert_eq!(range, 4..25);
}

#[test]
fn outside_url_is_none() {
    assert_eq!(url("see https://pve1:8006/#v1 now", 1), None);
    assert_eq!(url("see https://pve1:8006/#v1 now", 26), None);
}

#[test]
fn trailing_punctuation_excluded() {
    assert_eq!(url("(https://a.b/c).", 5).as_deref(), Some("https://a.b/c"));
    assert_eq!(
        url("go to http://a.b/c, ok", 8).as_deref(),
        Some("http://a.b/c")
    );
    assert_eq!(
        url("\"https://a.b/c\"", 3).as_deref(),
        Some("https://a.b/c")
    );
}

#[test]
fn balanced_brackets_kept() {
    assert_eq!(
        url("https://en.wikipedia.org/wiki/Foo_(bar)", 10).as_deref(),
        Some("https://en.wikipedia.org/wiki/Foo_(bar)")
    );
}

#[test]
fn only_http_and_https() {
    assert_eq!(url("http://a.b", 2).as_deref(), Some("http://a.b"));
    assert_eq!(url("file:///etc/passwd", 3), None);
    assert_eq!(url("example.com/path", 3), None);
    assert_eq!(url("https://", 3), None);
}

#[test]
fn char_indices_with_wide_chars() {
    let line = "界 https://a.b";
    let (range, u) = url_at(line, 5).unwrap();
    assert_eq!(u, "https://a.b");
    assert_eq!(range, 2..13);
}

#[test]
fn line_text_skips_spacers_and_trims() {
    let mut m = TerminalModel::new(TermSize { cols: 20, rows: 3 }, 100);
    m.advance("界 https://a.b".as_bytes());
    assert_eq!(m.line_text(0), "界 https://a.b");
    assert_eq!(m.line_text(1), "");
    assert_eq!(m.line_text(99), "");
    assert_eq!(m.line_text(-5), "");
}

#[test]
fn col_to_char_index_accounts_for_wide_chars() {
    let mut m = TerminalModel::new(TermSize { cols: 20, rows: 3 }, 100);
    m.advance("界 https://a.b".as_bytes());
    assert_eq!(m.col_to_char_index(0, 0), 0);
    assert_eq!(m.col_to_char_index(0, 1), 0); // spacer half of 界
    assert_eq!(m.col_to_char_index(0, 2), 1);
    assert_eq!(m.col_to_char_index(0, 3), 2);
    let idx = m.col_to_char_index(0, 5);
    assert_eq!(url_at(&m.line_text(0), idx).unwrap().1, "https://a.b");
}

#[test]
fn line_text_reads_scrollback() {
    let mut m = TerminalModel::new(TermSize { cols: 10, rows: 2 }, 100);
    m.advance(b"one\r\ntwo\r\nthree");
    assert_eq!(m.line_text(0), "two");
    assert_eq!(m.line_text(1), "three");
    assert_eq!(m.line_text(-1), "one");
}
