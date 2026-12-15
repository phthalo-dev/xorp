use xorp_tmux::command::*;
use xorp_tmux::{PaneId, WindowId};

fn decode(lines: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for l in lines {
        let rest = l.strip_prefix("send-keys -H -t %7 ").expect("prefix");
        for h in rest.split(' ') {
            out.push(u8::from_str_radix(h, 16).unwrap());
        }
    }
    out
}

#[test]
fn quote_escapes_single_quote() {
    assert_eq!(quote("it's"), r"'it'\''s'");
    assert_eq!(quote("plain"), "'plain'");
    assert_eq!(quote(""), "''");
}

#[test]
fn send_keys_hex_round_trips_every_byte() {
    let bytes: Vec<u8> = (0..=255u8).collect();
    let lines = send_keys(PaneId(7), &bytes);
    assert_eq!(decode(&lines), bytes);
    assert!(lines[0].starts_with("send-keys -H -t %7 00 01 02"));
    assert!(lines.iter().all(|l| !l.contains('\n')));
    assert!(lines[0].contains(" 0a "));
    assert!(lines[0].contains(" ff") || lines.last().unwrap().ends_with("ff"));
}

#[test]
fn send_keys_chunks_at_512() {
    let bytes = vec![0x41u8; 1300];
    let lines = send_keys(PaneId(7), &bytes);
    assert_eq!(lines.len(), 3);
    let counts: Vec<usize> = lines
        .iter()
        .map(|l| {
            l.strip_prefix("send-keys -H -t %7 ")
                .unwrap()
                .split(' ')
                .count()
        })
        .collect();
    assert_eq!(counts, vec![512, 512, 276]);
    assert_eq!(SEND_KEYS_CHUNK, 512);
    assert!(send_keys(PaneId(7), &[]).is_empty());
}

#[test]
fn new_window_quotes_name_and_command() {
    assert_eq!(
        new_window(Some("200 dns"), Some("pct enter 200")),
        "new-window -P -F '#{window_id} #{pane_id}' -n '200 dns' 'pct enter 200'"
    );
    assert_eq!(
        new_window(None, None),
        "new-window -P -F '#{window_id} #{pane_id}'"
    );
    assert_eq!(
        new_window(Some("it's"), None),
        r"new-window -P -F '#{window_id} #{pane_id}' -n 'it'\''s'"
    );
}

#[test]
fn resize_and_split_shapes() {
    assert_eq!(refresh_client_size(120, 40), "refresh-client -C 120x40");
    assert_eq!(
        set_window_size_latest(),
        "set-option -t xorp window-size latest"
    );
    assert_eq!(
        split_window(PaneId(3), true),
        "split-window -h -t %3 -P -F '#{pane_id}'"
    );
    assert_eq!(
        split_window(PaneId(3), false),
        "split-window -v -t %3 -P -F '#{pane_id}'"
    );
    assert_eq!(kill_pane(PaneId(3)), "kill-pane -t %3");
    assert_eq!(kill_window(WindowId(2)), "kill-window -t @2");
    assert_eq!(select_pane(PaneId(3)), "select-pane -t %3");
    assert_eq!(
        resize_pane(PaneId(3), Axis::Width, 80),
        "resize-pane -t %3 -x 80"
    );
    assert_eq!(
        resize_pane(PaneId(3), Axis::Height, 24),
        "resize-pane -t %3 -y 24"
    );
    assert_eq!(
        capture_pane(PaneId(3), false),
        "capture-pane -p -e -J -t %3 -S -"
    );
    assert_eq!(
        capture_pane(PaneId(3), true),
        "capture-pane -p -e -J -t %3 -S - -a"
    );
    let _ = WindowId(1);
}

#[test]
fn list_formats_use_spaces() {
    assert_eq!(
        list_windows(),
        "list-windows -t xorp -F '#{window_id} #{window_index} #{window_layout} #{window_active} #{window_name}'"
    );
    assert_eq!(
        list_panes(),
        "list-panes -s -t xorp -F '#{pane_id} #{window_id} #{pane_active}'"
    );
    let m = pane_modes(PaneId(4));
    assert!(m.starts_with("display-message -p -t %4 '#{cursor_x} #{cursor_y} #{alternate_on}"));
    assert!(m.ends_with(
        "#{mouse_all_flag} #{alternate_saved_x} #{alternate_saved_y} #{bracket_paste_flag}'"
    ));
    assert_eq!(m.matches("#{").count(), 18);
    assert!(!m.contains('\t'));
}
