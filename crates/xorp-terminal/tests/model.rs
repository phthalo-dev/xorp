use xorp_terminal::{CellFlags, TermColor, TermEvent, TermSize, TerminalModel};

fn model(cols: u16, rows: u16) -> TerminalModel {
    TerminalModel::new(TermSize { cols, rows }, 1000)
}

#[test]
fn plain_text_lands_in_grid() {
    let mut m = model(10, 3);
    m.advance(b"hi");
    let s = m.snapshot();
    assert_eq!(s.rows[0][0].ch, 'h');
    assert_eq!(s.rows[0][1].ch, 'i');
    assert_eq!(s.cursor, Some((2, 0)));
}

#[test]
fn sgr_colors_are_reported() {
    let mut m = model(10, 3);
    m.advance(b"\x1b[31mR\x1b[38;2;1;2;3mT\x1b[0m");
    let s = m.snapshot();
    assert_eq!(s.rows[0][0].fg, TermColor::Named(1));
    assert_eq!(s.rows[0][1].fg, TermColor::Rgb(1, 2, 3));
}

#[test]
fn wide_char_takes_two_cells() {
    let mut m = model(10, 3);
    m.advance("界a".as_bytes());
    let s = m.snapshot();
    assert!(s.rows[0][0].flags.contains(CellFlags::WIDE));
    assert!(s.rows[0][1].flags.contains(CellFlags::WIDE_SPACER));
    assert_eq!(s.rows[0][2].ch, 'a');
}

#[test]
fn resize_reflows_dimensions() {
    let mut m = model(10, 3);
    m.resize(TermSize { cols: 40, rows: 5 });
    let s = m.snapshot();
    assert_eq!(s.size, TermSize { cols: 40, rows: 5 });
    assert_eq!(s.rows.len(), 5);
    assert!(s.rows.iter().all(|r| r.len() == 40));
}

#[test]
fn title_and_bell_events() {
    let mut m = model(10, 3);
    m.advance(b"\x1b]0;pve1\x07\x07");
    let ev = m.take_events();
    assert!(ev.contains(&TermEvent::Title("pve1".into())));
    assert!(ev.contains(&TermEvent::Bell));
    assert!(m.take_events().is_empty());
}

#[test]
fn dsr_produces_pty_write() {
    let mut m = model(10, 3);
    m.advance(b"\x1b[6n");
    let ev = m.take_events();
    assert!(
        ev.iter()
            .any(|e| matches!(e, TermEvent::PtyWrite(b) if b.starts_with(b"\x1b[")))
    );
}

#[test]
fn bracketed_paste_mode_tracked() {
    let mut m = model(10, 3);
    assert!(!m.mode().bracketed_paste);
    m.advance(b"\x1b[?2004h");
    assert!(m.mode().bracketed_paste);
}

#[test]
fn hidden_cursor_reports_none() {
    let mut m = model(5, 2);
    m.advance(b"\x1b[?25l");
    assert_eq!(m.snapshot().cursor, None);
    m.advance(b"\x1b[?25h");
    assert!(m.snapshot().cursor.is_some());
}

#[test]
#[ignore = "throughput; run with --release"]
fn large_output_throughput() {
    let mut m = TerminalModel::new(
        TermSize {
            cols: 120,
            rows: 40,
        },
        10_000,
    );
    let mut data = Vec::new();
    let mut i = 0u32;
    while data.len() < 5 * 1024 * 1024 {
        data.extend_from_slice(
            format!(
                "\x1b[3{}mline {i} the quick brown fox jumps over the lazy dog\x1b[0m\r\n",
                i % 8
            )
            .as_bytes(),
        );
        i += 1;
    }
    let start = std::time::Instant::now();
    for chunk in data.chunks(4096) {
        m.advance(chunk);
    }
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 1.0, "took {elapsed:?}");
}
