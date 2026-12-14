//! Container shells: ⌘⇧E lists the node's LXC containers in an overlay;
//! Enter opens `pct enter <vmid>` in a new tmux window.
//!
//! An SSH-only node's list comes from `pct list`, fetched on the tokio
//! runtime, never on the UI thread; a tree node's is the tree's own
//! ([`ContainerPicker::list`]). Only running containers can be entered;
//! stopped ones are listed dimmed.

use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px,
};
use xorp_ssh::{ExecOutput, SshConnection};

use crate::keymap::{CONTAINER_PICKER_CONTEXT, PickerChoose, PickerClose, PickerDown, PickerUp};
use crate::session::{self, error_message};
use crate::text_input::TextInput;
use crate::theme::{ActiveThemeExt, TerminalTheme};

const PLACEHOLDER: &str = "Filter by id or name";
const RUNNING: &str = "running";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    pub vmid: u32,
    pub status: String,
    pub name: String,
}

impl Container {
    pub fn is_running(&self) -> bool {
        self.status == RUNNING
    }

    /// The new window's name, which becomes the tab's `{host}: {label}`.
    pub fn window_name(&self) -> String {
        format!("{} {}", self.vmid, self.name).trim().to_owned()
    }

    /// vmid is a number, so the command cannot carry anything else.
    pub fn command(&self) -> String {
        format!("pct enter {}", self.vmid)
    }
}

/// `line[from..to]`, clamped to the line and empty rather than panicking
/// off a character boundary.
fn slice(line: &str, from: usize, to: usize) -> &str {
    let to = to.min(line.len());
    if from >= to {
        return "";
    }
    line.get(from..to).unwrap_or("")
}

/// The name: the last whitespace-delimited token (hostnames have no
/// spaces), as long as it lies past the status column. A `Lock` value wider
/// than its column (`snapshot-delete`) pushes the name right, so the Name
/// header's offset cannot be trusted.
fn name_of(line: &str, status_end: usize) -> String {
    let start = line
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(i, c)| i + c.len_utf8());
    if start < status_end {
        return String::new();
    }
    line[start..].to_owned()
}

/// Parses `pct list` stdout. Columns come from the header's offsets, so an
/// empty `Lock` cell does not shift the name. `VMID` is right-aligned under
/// its header: the id is whatever precedes the `Status` column.
pub fn parse_pct_list(stdout: &str) -> Vec<Container> {
    let mut lines = stdout.lines().map(str::trim_end).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return Vec::new();
    };
    let (Some(status_at), Some(name_at)) = (header.find("Status"), header.find("Name")) else {
        return Vec::new();
    };
    if !header.contains("VMID") {
        return Vec::new();
    }
    let status_end = header
        .find("Lock")
        .filter(|&lock| lock > status_at && lock < name_at)
        .unwrap_or(name_at);
    lines
        .filter_map(|line| {
            let vmid = slice(line, 0, status_at).trim().parse().ok()?;
            let status = slice(line, status_at, status_end).trim();
            if status.is_empty() {
                return None;
            }
            Some(Container {
                vmid,
                status: status.to_owned(),
                name: name_of(line, status_end),
            })
        })
        .collect()
}

/// The containers matching `query` (vmid or name, case-insensitive), running
/// ones first, each group in list order.
pub fn visible<'a>(containers: &'a [Container], query: &str) -> Vec<&'a Container> {
    let query = query.trim().to_lowercase();
    let mut shown: Vec<_> = containers
        .iter()
        .filter(|c| {
            query.is_empty()
                || c.vmid.to_string().contains(&query)
                || c.name.to_lowercase().contains(&query)
        })
        .collect();
    shown.sort_by_key(|c| !c.is_running());
    shown
}

fn pct_missing(host: &str) -> String {
    format!("pct isn't available on {host} (not a Proxmox node?)")
}

/// Why `pct list` did not give a list, or `None` if it exited 0.
pub fn pct_failure(out: &ExecOutput, host: &str) -> Option<String> {
    if out.status == Some(0) {
        return None;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if out.status == Some(127) || stderr.to_lowercase().contains("not found") {
        return Some(pct_missing(host));
    }
    let first = stderr.lines().map(str::trim).find(|l| !l.is_empty());
    Some(match (first, out.status) {
        (Some(line), _) => line.to_owned(),
        (None, Some(code)) => format!("pct list failed (exit {code})"),
        (None, None) => "pct list ended without an exit status".to_owned(),
    })
}

/// What the picker shows in place of a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Loading,
    /// Nothing to pick from: why.
    Message(String),
    List(Vec<Container>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    /// Enter (or a click) on a running container.
    Choose(Container),
    Close,
}

pub struct ContainerPicker {
    host: String,
    status: Status,
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    /// Index among the selectable (running) rows shown.
    selected: usize,
    last_query: String,
    _load: Option<Task<()>>,
}

impl EventEmitter<PickerEvent> for ContainerPicker {}

impl ContainerPicker {
    /// Shows `message` and nothing else (plain shell, no live link).
    pub fn message(
        host: &str,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let picker = Self::new(host, Status::Message(message), cx);
        window.focus(&picker.focus_handle, cx);
        picker
    }

    /// Lists `containers` (a tree node's, from the API) at once.
    pub fn list(
        host: &str,
        containers: Vec<Container>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let picker = Self::new(host, Status::List(containers), cx);
        window.focus(&picker.input.focus_handle(cx), cx);
        picker
    }

    /// Runs `pct list` over `connection` (on tokio) and lists the result.
    pub fn load(
        host: &str,
        connection: SshConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut picker = Self::new(host, Status::Loading, cx);
        window.focus(&picker.focus_handle, cx);
        let host = host.to_owned();
        picker._load = Some(cx.spawn_in(window, async move |this, cx| {
            let result = session::spawn_exec(connection, "pct list".to_owned()).await;
            let status = match result {
                Err(e) => Status::Message(error_message(&e, &host)),
                Ok(out) => match pct_failure(&out, &host) {
                    Some(message) => Status::Message(message),
                    None => Status::List(parse_pct_list(&String::from_utf8_lossy(&out.stdout))),
                },
            };
            let _ = this.update_in(cx, |picker, window, cx| {
                let has_list = matches!(status, Status::List(_));
                picker.status = status;
                picker.selected = 0;
                // The filter field exists only with a list; Esc keeps
                // working either way, as both sit in the picker's context.
                if has_list {
                    window.focus(&picker.input.focus_handle(cx), cx);
                }
                cx.notify();
            });
        }));
        picker
    }

    fn new(host: &str, status: Status, cx: &mut Context<Self>) -> Self {
        let theme = TerminalTheme::from_theme(cx.theme());
        let input = cx.new(|cx| TextInput::new(PLACEHOLDER, theme.foreground, theme.cursor, cx));
        Self {
            host: host.to_owned(),
            status,
            input,
            focus_handle: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            selected: 0,
            last_query: String::new(),
            _load: None,
        }
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).text().to_owned()
    }

    /// The selectable rows now shown.
    fn selectable(&self, cx: &App) -> Vec<Container> {
        match &self.status {
            Status::List(all) => visible(all, &self.query(cx))
                .into_iter()
                .filter(|c| c.is_running())
                .cloned()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.selectable(cx).len();
        if count == 0 {
            return;
        }
        self.selected = self.selected.min(count - 1);
        self.selected = if forward {
            (self.selected + 1).min(count - 1)
        } else {
            self.selected.saturating_sub(1)
        };
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn choose_selected(&mut self, _: &PickerChoose, _: &mut Window, cx: &mut Context<Self>) {
        let rows = self.selectable(cx);
        if let Some(c) = rows.get(self.selected.min(rows.len().saturating_sub(1))) {
            cx.emit(PickerEvent::Choose(c.clone()));
        }
    }

    /// Replaces the list with `message` (the node lost its link).
    pub fn show_message(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.status = Status::Message(message);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// A click on the picker's chrome keeps typing going to the filter.
    fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, Status::List(_)) {
            window.focus(&self.input.focus_handle(cx), cx);
        }
    }

    fn close(&mut self, _: &PickerClose, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(PickerEvent::Close);
    }
}

impl Focusable for ContainerPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ContainerPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];

        // A new filter starts at the top.
        let query = self.query(cx);
        if query != self.last_query {
            self.last_query = query.clone();
            self.selected = 0;
        }

        let body = match &self.status {
            Status::Loading => div()
                .text_color(muted)
                .child("Loading containers…")
                .into_any_element(),
            Status::Message(text) => div()
                .text_color(theme.foreground)
                .children(text.lines().map(|l| div().child(l.to_owned())))
                .into_any_element(),
            Status::List(all) => {
                let shown = visible(all, &query);
                if shown.is_empty() {
                    let text = if all.is_empty() {
                        "No containers on this node."
                    } else {
                        "No matching containers."
                    };
                    div().text_color(muted).child(text).into_any_element()
                } else {
                    let mut running = 0;
                    let selected = self.selected;
                    let rows: Vec<_> = shown
                        .into_iter()
                        .enumerate()
                        .map(|(i, c)| {
                            let enabled = c.is_running();
                            let is_selected = enabled && {
                                running += 1;
                                running - 1 == selected
                            };
                            let row = div()
                                .id(("container", i))
                                .flex()
                                .gap(px(12.))
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(4.))
                                .text_color(if enabled { theme.foreground } else { muted })
                                .when(is_selected, |d| d.bg(theme.selection))
                                .child(div().w(px(56.)).flex_none().child(c.vmid.to_string()))
                                .child(div().flex_1().child(c.name.clone()))
                                .child(
                                    div().flex_none().text_size(px(12.)).child(c.status.clone()),
                                );
                            if enabled {
                                let chosen = c.clone();
                                row.cursor_pointer()
                                    .hover(|s| s.bg(theme.selection))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(PickerEvent::Choose(chosen.clone()))
                                    }))
                            } else {
                                row
                            }
                        })
                        .collect();
                    div()
                        .id("container-list")
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .max_h(px(340.))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .children(rows)
                        .into_any_element()
                }
            }
        };

        let filter = matches!(self.status, Status::List(_)).then(|| {
            div()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme.selection)
                .bg(theme.ansi[0].opacity(0.5))
                .text_size(px(15.))
                .child(self.input.clone())
        });

        div()
            .key_context(CONTAINER_PICKER_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|p, _, window, cx| p.focus_filter(window, cx)),
            )
            .on_action(cx.listener(Self::choose_selected))
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(|p, _: &PickerUp, _, cx| p.step(false, cx)))
            .on_action(cx.listener(|p, _: &PickerDown, _, cx| p.step(true, cx)))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(14.))
            .child(
                div()
                    .text_size(px(18.))
                    .font_weight(FontWeight::BOLD)
                    .child(format!("Container shell on {}", self.host)),
            )
            .children(filter)
            .child(body)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child("↑↓ choose · Enter opens a shell · Esc closes"),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `pct list` pads to fixed columns; VMID is right-aligned.
    fn row(vmid: &str, status: &str, lock: &str, name: &str) -> String {
        format!("{vmid:>10} {status:<10} {lock:<12} {name}")
    }

    fn c(vmid: u32, status: &str, name: &str) -> Container {
        Container {
            vmid,
            status: status.into(),
            name: name.into(),
        }
    }

    fn out(status: Option<u32>, stderr: &str) -> ExecOutput {
        ExecOutput {
            status,
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn parse_pct_list_with_and_without_lock() {
        let header = row("VMID", "Status", "Lock", "Name");
        assert_eq!(header, "      VMID Status     Lock         Name");
        let text = [
            header,
            row("100", "running", "", "web"),
            row("101", "stopped", "", "db-old"),
            row("200", "running", "backup", "dns"),
            row("12345", "running", "", "big"),
        ]
        .join("\n")
            + "\n\n  \n";
        assert_eq!(
            parse_pct_list(&text),
            vec![
                c(100, "running", "web"),
                c(101, "stopped", "db-old"),
                c(200, "running", "dns"),
                c(12345, "running", "big"),
            ]
        );
        // Trailing whitespace on rows, CRLF line ends.
        let text = format!(
            "{}  \r\n{}   \r\n",
            row("VMID", "Status", "Lock", "Name"),
            row("7", "running", "", "x")
        );
        assert_eq!(parse_pct_list(&text), vec![c(7, "running", "x")]);

        // A lock wider than its column pushes the name right.
        let text = format!(
            "{}\n{}\n{}\n",
            row("VMID", "Status", "Lock", "Name"),
            row("300", "running", "snapshot-delete", "cache"),
            row("301", "stopped", "", "tail"),
        );
        assert_eq!(
            parse_pct_list(&text),
            vec![c(300, "running", "cache"), c(301, "stopped", "tail")]
        );

        // A node whose output has no Lock column, left-aligned ids.
        let text = "VMID       Status     Name\n100        running    web\n";
        assert_eq!(parse_pct_list(text), vec![c(100, "running", "web")]);
    }

    #[test]
    fn parse_pct_list_multibyte_whitespace_and_long_status() {
        // Unicode whitespace in a name splits it like a space, without
        // slicing into the multi-byte character.
        for (name, want) in [("web\u{a0}srv", "srv"), ("db\u{3000}main", "main")] {
            let text = format!(
                "{}\n{}\n",
                row("VMID", "Status", "Lock", "Name"),
                row("500", "running", "", name)
            );
            assert_eq!(parse_pct_list(&text), vec![c(500, "running", want)]);
        }
        assert_eq!(name_of("a\u{3000}b", 0), "b");
        assert_eq!(name_of("\u{a0}", 0), "");

        // A status wider than its column still leaves the name whole.
        let text = format!(
            "{}\n{}\n",
            row("VMID", "Status", "Lock", "Name"),
            row("400", "suspended-for-a-while", "", "app")
        );
        let got = parse_pct_list(&text);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].vmid, got[0].name.as_str()), (400, "app"));
    }

    #[test]
    fn parse_pct_list_empty() {
        assert!(parse_pct_list("").is_empty());
        assert!(parse_pct_list("\n  \n").is_empty());
        let header = row("VMID", "Status", "Lock", "Name");
        assert!(parse_pct_list(&header).is_empty());
        assert!(parse_pct_list(&format!("{header}\n")).is_empty());
        // Not a pct header: nothing to go by.
        assert!(parse_pct_list("bash: pct: command not found").is_empty());
    }

    #[test]
    fn parse_pct_list_skips_unparseable_rows() {
        let text = format!(
            "{}\n{}\ngarbage\n{}\n",
            row("VMID", "Status", "Lock", "Name"),
            row("abc", "running", "", "bad"),
            row("5", "stopped", "", "ok"),
        );
        assert_eq!(parse_pct_list(&text), vec![c(5, "stopped", "ok")]);
    }

    #[test]
    fn picker_filter_matches_vmid_and_name() {
        let all = vec![
            c(100, "stopped", "web"),
            c(101, "running", "db"),
            c(200, "running", "dns"),
            c(201, "stopped", "DNS-backup"),
        ];
        let ids = |q| visible(&all, q).iter().map(|c| c.vmid).collect::<Vec<_>>();
        // Running first, then stopped, each in list order.
        assert_eq!(ids(""), [101, 200, 100, 201]);
        assert_eq!(ids("  "), [101, 200, 100, 201]);
        assert_eq!(ids("dns"), [200, 201]);
        assert_eq!(ids("20"), [200, 201]);
        assert_eq!(ids("1"), [101, 100, 201]);
        assert_eq!(ids("WEB"), [100]);
        assert!(ids("zzz").is_empty());
    }

    #[test]
    fn pct_failure_wording() {
        assert_eq!(pct_failure(&out(Some(0), ""), "pve1"), None);
        let missing = "pct isn't available on pve1 (not a Proxmox node?)";
        assert_eq!(pct_failure(&out(Some(127), ""), "pve1").unwrap(), missing);
        assert_eq!(
            pct_failure(&out(Some(1), "bash: pct: command not found\n"), "pve1").unwrap(),
            missing
        );
        assert_eq!(
            pct_failure(&out(Some(255), "\nunable to open file\nsecond\n"), "pve1").unwrap(),
            "unable to open file"
        );
        assert!(
            pct_failure(&out(Some(2), ""), "pve1")
                .unwrap()
                .contains("exit 2")
        );
        assert!(pct_failure(&out(None, ""), "pve1").is_some());
    }
}
