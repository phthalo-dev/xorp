//! A guest overview's Snapshots section.
//!
//! - **Take snapshot:** a name, checked as typed against the copy table's
//!   rule and the names already taken; a description; and `Include RAM`,
//!   offered only for a running VM and off by default.
//! - **The list,** newest first, `You are here` on the snapshot the guest
//!   runs on. Each row offers Roll back and Delete, each behind a confirm
//!   whose default focus is Cancel: Enter there and Esc both cancel.
//!
//! Each call runs through [`Servers::snapshot_action`]: the guest is busy
//! (nothing else is offered) until its task ends, the tasks panel shows the
//! task, and its end reloads the list (and, after a rollback, the status
//! and config). A refused call clears the busy mark and the workspace says
//! why, as for power actions; the list stays.

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, prelude::FluentBuilder,
    px,
};
use proxmox_api::{GuestKind, Snapshot, Upid};

use crate::guest_detail::config::BUSY_TEXT;
use crate::guest_detail::view::detail_label;
use crate::guest_detail::{DetailData, DetailKind};
use crate::host_key_prompt::button;
use crate::keymap::{
    FocusNext, FocusPrev, SNAPSHOT_CONFIRM_CONTEXT, SnapshotConfirmCancel, SnapshotConfirmPress,
};
use crate::servers::{Servers, SnapshotAction};
use crate::text_input::TextInput;
use crate::theme::{ActiveThemeExt, TerminalTheme};

/// The copy table's current-state marker.
pub const HERE_TEXT: &str = "You are here";
/// The copy table's name rule.
pub const NAME_INVALID: &str =
    "Use a letter first, then letters, digits, _ or -, up to 40 characters.";
/// A name the guest already has a snapshot under.
pub const NAME_TAKEN: &str = "There is already a snapshot with this name.";
/// The copy table's RAM checkbox.
pub const INCLUDE_RAM: &str = "Include RAM";
/// The most characters a snapshot name has.
const NAME_MAX: usize = 40;

/// `^[A-Za-z][A-Za-z0-9_-]{0,39}$`.
pub fn valid_snapshot_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && s.len() <= NAME_MAX
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapRow {
    pub name: String,
    pub snaptime: Option<i64>,
    pub description: String,
    pub vmstate: bool,
    /// The guest runs on this snapshot: `You are here`.
    pub here: bool,
}

/// The list newest first by `snaptime` (those without one last, in the
/// server's order), `here` marking the snapshot the guest runs on.
pub fn snapshot_rows(list: &[Snapshot], here: Option<&str>) -> Vec<SnapRow> {
    let mut rows: Vec<SnapRow> = list
        .iter()
        .map(|s| SnapRow {
            name: s.name.clone(),
            snaptime: s.snaptime,
            description: s.description.clone(),
            vmstate: s.vmstate,
            here: here == Some(s.name.as_str()),
        })
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.snaptime));
    rows
}

/// Unix seconds as local `YYYY-MM-DD HH:MM`.
#[cfg(unix)]
pub fn snap_time_text(secs: i64) -> String {
    let t = secs as libc::time_t;
    // SAFETY: `localtime_r` writes only into `tm`, which we own; a zeroed
    // `tm` is a valid value of that plain C struct.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if !ok {
        return utc_time_text(secs);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// Unix seconds as `YYYY-MM-DD HH:MM` in UTC, where there is no
/// `localtime_r`.
#[cfg(not(unix))]
pub fn snap_time_text(secs: i64) -> String {
    utc_time_text(secs)
}

/// Unix seconds as `YYYY-MM-DD HH:MM` in UTC (days to the civil date as in
/// Howard Hinnant's `civil_from_days`).
fn utc_time_text(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        rem / 60 % 60
    )
}

/// The copy table's rollback confirm; `name` is the guest's.
pub fn rollback_text(name: &str, snapshot: &str) -> String {
    format!("Roll back {name} to {snapshot}? Changes since that snapshot are lost.")
}

/// The copy table's delete confirm; `name` is the guest's.
pub fn delete_text(snapshot: &str, name: &str) -> String {
    format!("Delete snapshot {snapshot} of {name}? This can't be undone.")
}

/// Whether `Include RAM` is offered: only for a running VM.
pub fn include_ram_shown(kind: GuestKind, running: bool) -> bool {
    kind == GuestKind::Qemu && running
}

/// Why `name` can't be taken: the rule, or a name already in `list`.
/// `None` for an empty name (Take is just off).
pub fn name_error(name: &str, list: &[Snapshot]) -> Option<&'static str> {
    if name.is_empty() {
        None
    } else if !valid_snapshot_name(name) {
        Some(NAME_INVALID)
    } else if list.iter().any(|s| s.name == name) {
        Some(NAME_TAKEN)
    } else {
        None
    }
}

/// What a confirm is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Rollback(String),
    Delete(String),
}

impl Ask {
    fn snapshot(&self) -> &str {
        match self {
            Ask::Rollback(s) | Ask::Delete(s) => s,
        }
    }

    /// The confirm button's label.
    fn label(&self) -> &'static str {
        match self {
            Ask::Rollback(_) => "Roll back",
            Ask::Delete(_) => "Delete",
        }
    }
}

/// An overview's Snapshots section.
pub struct SnapshotsSection {
    data: Entity<DetailData>,
    servers: Entity<Servers>,
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    /// `Include RAM`, off until ticked.
    include_ram: bool,
    /// The confirm shown, and its text.
    confirm: Option<(Ask, SharedString)>,
    /// The call in flight, until the server answers.
    sending: Option<Task<()>>,
    /// Why the last call wasn't sent (no client, guest gone, …).
    notice: Option<String>,
    /// A snapshot was taken: empty the form on the next draw.
    clear_form: bool,
    focus_handle: FocusHandle,
    cancel_focus: FocusHandle,
    confirm_focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl SnapshotsSection {
    pub fn new(servers: Entity<Servers>, data: Entity<DetailData>, cx: &mut Context<Self>) -> Self {
        let theme = TerminalTheme::from_theme(cx.theme());
        let (fg, cursor) = (theme.foreground, theme.cursor);
        let name = cx.new(|cx| TextInput::new("name", fg, cursor, cx));
        let description = cx.new(|cx| TextInput::new("description (optional)", fg, cursor, cx));
        let subs = vec![
            cx.observe(&data, |_, _, cx| cx.notify()),
            cx.observe(&servers, |_, _, cx| cx.notify()),
            // The name is checked as typed.
            cx.observe(&name, |_, _, cx| cx.notify()),
        ];
        SnapshotsSection {
            data,
            servers,
            name,
            description,
            include_ram: false,
            confirm: None,
            sending: None,
            notice: None,
            clear_form: false,
            focus_handle: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            confirm_focus: cx.focus_handle(),
            _subs: subs,
        }
    }

    /// The confirm's text while one is shown.
    pub fn confirming(&self) -> Option<&str> {
        self.confirm.as_ref().map(|(_, text)| text.as_ref())
    }

    /// The list as drawn (empty until it loads).
    pub fn rows(&self, cx: &App) -> Vec<SnapRow> {
        self.data
            .read(cx)
            .snapshots
            .as_ref()
            .map(|(list, here)| snapshot_rows(list, here.as_deref()))
            .unwrap_or_default()
    }

    /// The guest has an action (this section's call, its task, a power
    /// action or a config save) in flight.
    fn busy(&self, cx: &App) -> bool {
        let data = self.data.read(cx);
        self.sending.is_some()
            || self
                .servers
                .read(cx)
                .state(&data.server)
                .is_some_and(|s| s.pending.contains(&data.vmid))
    }

    /// What shows under the name.
    pub fn name_message(&self, cx: &App) -> Option<&'static str> {
        let list = self.data.read(cx).snapshots.as_ref();
        let list = list.map_or(&[][..], |(list, _)| list.as_slice());
        name_error(self.name.read(cx).text(), list)
    }

    /// Whether `Include RAM` is offered now.
    pub fn ram_offered(&self, cx: &App) -> bool {
        let data = self.data.read(cx);
        include_ram_shown(data.kind, data.running())
    }

    pub fn toggle_ram(&mut self, cx: &mut Context<Self>) {
        self.include_ram = !self.include_ram;
        cx.notify();
    }

    /// Take is on: a valid, new name (the list loaded, to know), and the
    /// guest not busy.
    pub fn can_take(&self, cx: &App) -> bool {
        self.data.read(cx).snapshots.is_some()
            && valid_snapshot_name(self.name.read(cx).text())
            && self.name_message(cx).is_none()
            && !self.busy(cx)
    }

    /// Takes a snapshot from the form, if Take is on.
    pub fn take(&mut self, cx: &mut Context<Self>) {
        if !self.can_take(cx) {
            return;
        }
        let action = SnapshotAction::Create {
            name: self.name.read(cx).text().to_owned(),
            description: self.description.read(cx).text().trim().to_owned(),
            vmstate: self.include_ram && self.ram_offered(cx),
        };
        self.send(action, cx);
    }

    /// Asks to roll back to or delete a snapshot, Cancel focused. Nothing
    /// while the guest is busy or a confirm is already shown.
    pub fn ask(&mut self, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_some() || self.busy(cx) {
            return;
        }
        let guest = {
            let data = self.data.read(cx);
            detail_label(self.servers.read(cx), &data.server, data.vmid)
        };
        let text = match &ask {
            Ask::Rollback(snapshot) => rollback_text(&guest, snapshot),
            Ask::Delete(snapshot) => delete_text(snapshot, &guest),
        };
        self.confirm = Some((ask, text.into()));
        window.focus(&self.cancel_focus, cx);
        cx.notify();
    }

    /// A confirm whose snapshot the list no longer has (deleted elsewhere,
    /// then reloaded) can't be drawn, answered or cancelled: it goes, and
    /// the section takes focus back if the confirm had it.
    fn drop_orphaned_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ask, _)) = &self.confirm else {
            return;
        };
        if self.rows(cx).iter().any(|r| r.name == ask.snapshot()) {
            return;
        }
        self.confirm = None;
        let had_focus = self.cancel_focus.is_focused(window)
            || self.confirm_focus.is_focused(window)
            || window.focused(cx).is_none();
        if had_focus {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Enter in the confirm: presses the focused button.
    fn press(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_focus.is_focused(window) {
            self.confirmed(window, cx);
        } else {
            self.cancel(window, cx);
        }
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((ask, _)) = self.confirm.take() else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        let name = ask.snapshot().to_owned();
        let action = match ask {
            Ask::Rollback(_) => SnapshotAction::Rollback { name },
            Ask::Delete(_) => SnapshotAction::Delete { name },
        };
        self.send(action, cx);
    }

    /// Tab / Shift-Tab in the confirm.
    fn focus_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm.is_none() {
            return;
        }
        let target = if self.cancel_focus.is_focused(window) {
            &self.confirm_focus
        } else {
            &self.cancel_focus
        };
        window.focus(target, cx);
        cx.notify();
    }

    fn send(&mut self, action: SnapshotAction, cx: &mut Context<Self>) {
        let (server, vmid) = {
            let data = self.data.read(cx);
            (data.server.clone(), data.vmid)
        };
        // A rollback changes the guest's state and config too.
        let reload: &'static [DetailKind] = match action {
            SnapshotAction::Rollback { .. } => &[
                DetailKind::Snapshots,
                DetailKind::Status,
                DetailKind::Config,
            ],
            _ => &[DetailKind::Snapshots],
        };
        let taking = matches!(action, SnapshotAction::Create { .. });
        let sent = self
            .servers
            .update(cx, |s, cx| s.snapshot_action(&server, vmid, action, cx));
        match sent {
            Err(why) => self.notice = Some(why),
            Ok(answer) => {
                self.notice = None;
                self.sending = Some(cx.spawn(async move |this, cx| {
                    let result = answer.await;
                    let _ = this.update(cx, |this, cx| this.on_answer(result, reload, taking, cx));
                }));
            }
        }
        cx.notify();
    }

    /// The server answered a call: once its task ends, `reload`. A refusal
    /// was already shown by the workspace; the list is loaded again in case
    /// it changed meanwhile.
    fn on_answer(
        &mut self,
        result: Result<Upid, String>,
        reload: &'static [DetailKind],
        taking: bool,
        cx: &mut Context<Self>,
    ) {
        self.sending = None;
        match result {
            Ok(upid) => {
                if taking {
                    self.clear_form = true;
                    self.include_ram = false;
                }
                self.data
                    .update(cx, |d, cx| d.reload_when_done(upid, reload, cx));
            }
            Err(_) => self
                .data
                .update(cx, |d, cx| d.want(DetailKind::Snapshots, cx)),
        }
        cx.notify();
    }

    fn boxed(&self, input: &Entity<TextInput>, cx: &App) -> gpui::Div {
        let theme = TerminalTheme::from_theme(cx.theme());
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .border_1()
            .border_color(theme.selection)
            .bg(theme.ansi[0].opacity(0.5))
            .child(input.clone())
    }

    fn text_button(
        &self,
        id: impl Into<gpui::ElementId>,
        text: &'static str,
        enabled: bool,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = TerminalTheme::from_theme(cx.theme());
        div()
            .id(id)
            .px(px(10.))
            .py(px(3.))
            .rounded(px(5.))
            .border_1()
            .border_color(theme.selection)
            .when(enabled, |d| {
                d.cursor_pointer().bg(theme.selection.opacity(0.6))
            })
            .when(!enabled, |d| d.text_color(theme.ansi[8]).opacity(0.6))
            .child(text)
    }

    fn form(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        let can_take = self.can_take(cx);
        let ram = self.ram_offered(cx).then(|| {
            let on = self.include_ram;
            div()
                .id("snapshot-ram")
                .flex()
                .gap(px(6.))
                .cursor_pointer()
                .child(if on { "☑" } else { "☐" })
                .child(INCLUDE_RAM)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_ram(cx)))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted)
                    .child("Take snapshot"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(self.boxed(&self.name, cx).w(px(200.)))
                    .child(self.boxed(&self.description, cx).flex_1().min_w(px(120.))),
            )
            .children(self.name_message(cx).map(|why| {
                div()
                    .text_size(px(12.))
                    .text_color(theme.ansi[1])
                    .child(why)
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        self.text_button("snapshot-take", "Take", can_take, cx)
                            .on_click(cx.listener(|this, _, _, cx| this.take(cx))),
                    )
                    .children(ram)
                    .children(
                        busy.then(|| div().text_size(px(12.)).text_color(muted).child(BUSY_TEXT)),
                    ),
            )
            .children(
                self.notice
                    .clone()
                    .map(|n| div().text_color(theme.ansi[1]).child(n)),
            )
            .into_any_element()
    }

    fn confirm_card(
        &self,
        ask: &Ask,
        text: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let cancel = button(
            "snapshot-cancel",
            "Cancel".into(),
            &self.cancel_focus,
            self.cancel_focus.is_focused(window),
            theme.selection,
            &theme,
        )
        .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx)));
        let confirm = button(
            "snapshot-confirm",
            ask.label().into(),
            &self.confirm_focus,
            self.confirm_focus.is_focused(window),
            theme.ansi[1].opacity(0.55),
            &theme,
        )
        .on_click(cx.listener(|this, _, window, cx| this.confirmed(window, cx)));
        div()
            .key_context(SNAPSHOT_CONFIRM_CONTEXT)
            .on_action(
                cx.listener(|this, _: &SnapshotConfirmPress, window, cx| this.press(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SnapshotConfirmCancel, window, cx| this.cancel(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FocusNext, window, cx| this.focus_step(window, cx)))
            .on_action(cx.listener(|this, _: &FocusPrev, window, cx| this.focus_step(window, cx)))
            .p(px(12.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.selection)
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().font_weight(FontWeight::MEDIUM).child(text))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(cancel)
                    .child(confirm),
            )
            .into_any_element()
    }

    fn row(
        &self,
        index: usize,
        row: &SnapRow,
        busy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        let enabled = !busy && self.confirm.is_none();
        let action = |id: &'static str, label: &'static str, ask: Ask, cx: &mut Context<Self>| {
            self.text_button((id, index), label, enabled, cx)
                .on_click(cx.listener(move |this, _, window, cx| this.ask(ask.clone(), window, cx)))
        };
        let rollback = action(
            "snapshot-rollback",
            "Roll back",
            Ask::Rollback(row.name.clone()),
            cx,
        );
        let delete = action(
            "snapshot-delete",
            "Delete",
            Ask::Delete(row.name.clone()),
            cx,
        );
        let confirm = self
            .confirm
            .as_ref()
            .filter(|(ask, _)| ask.snapshot() == row.name)
            .map(|(ask, text)| self.confirm_card(ask, text.clone(), window, cx));
        let title = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(row.name.clone()),
            )
            .children(row.snaptime.map(|t| {
                div()
                    .text_size(px(12.))
                    .text_color(muted)
                    .child(snap_time_text(t))
            }))
            .when(row.vmstate, |d| {
                d.child(div().text_size(px(11.)).text_color(muted).child("RAM"))
            })
            .when(row.here, |d| {
                d.child(
                    div()
                        .px(px(6.))
                        .rounded(px(4.))
                        .text_size(px(11.))
                        .bg(theme.ansi[4].opacity(0.4))
                        .child(HERE_TEXT),
                )
            });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme.selection.opacity(0.5))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(title)
                            .when(!row.description.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(muted)
                                        .child(row.description.clone()),
                                )
                            }),
                    )
                    .child(rollback)
                    .child(delete),
            )
            .children(confirm)
            .into_any_element()
    }
}

impl Focusable for SnapshotsSection {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SnapshotsSection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        self.drop_orphaned_confirm(window, cx);
        if std::mem::take(&mut self.clear_form) {
            for input in [self.name.clone(), self.description.clone()] {
                input.update(cx, |i, cx| i.set_text("", window, cx));
            }
        }
        let muted = theme.ansi[8];
        let busy = self.busy(cx);
        let root = div()
            .id("guest-snapshots")
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(self.form(busy, cx));
        let loaded = self.data.read(cx).snapshots.is_some();
        if !loaded {
            let text = self
                .data
                .read(cx)
                .error(DetailKind::Snapshots)
                .map_or_else(|| "Loading the snapshots…".to_owned(), str::to_owned);
            return root.child(div().text_color(muted).child(text));
        }
        let rows = self.rows(cx);
        if rows.is_empty() {
            return root.child(div().text_color(muted).child("No snapshots yet."));
        }
        let drawn: Vec<AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| self.row(i, row, busy, window, cx))
            .collect();
        root.child(div().flex().flex_col().children(drawn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(name: &str, snaptime: Option<i64>) -> Snapshot {
        Snapshot {
            name: name.into(),
            parent: None,
            snaptime,
            description: format!("about {name}"),
            vmstate: name == "base",
        }
    }

    #[test]
    fn name_rule() {
        assert!(valid_snapshot_name("pre-upgrade"));
        assert!(!valid_snapshot_name("1st"));
        assert!(!valid_snapshot_name(&format!("a{}", "b".repeat(40))), "41");
        assert!(valid_snapshot_name(&format!("a{}", "b".repeat(39))), "40");
        assert!(valid_snapshot_name("a_b-c"));
        assert!(valid_snapshot_name("Z"));
        assert!(!valid_snapshot_name(""));
        assert!(!valid_snapshot_name("a b"));
        assert!(!valid_snapshot_name("a.b"));
        assert!(!valid_snapshot_name("_a"));
        assert!(!valid_snapshot_name("é"));

        let list = [snap("base", Some(1)), snap("pre-upgrade", Some(2))];
        assert_eq!(name_error("", &list), None, "empty: Take is just off");
        assert_eq!(name_error("1st", &list), Some(NAME_INVALID));
        assert_eq!(name_error("base", &list), Some(NAME_TAKEN));
        assert_eq!(name_error("Base", &list), None, "names are case-sensitive");
        assert_eq!(name_error("nightly", &list), None);
    }

    #[test]
    fn rows_newest_first_with_here() {
        let list = [
            snap("base", Some(1_733_000_000)),
            snap("undated", None),
            snap("pre-upgrade", Some(1_734_000_000)),
            snap("mid", Some(1_733_500_000)),
        ];
        let rows = snapshot_rows(&list, Some("pre-upgrade"));
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["pre-upgrade", "mid", "base", "undated"]);
        let here: Vec<&str> = rows
            .iter()
            .filter(|r| r.here)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(here, vec!["pre-upgrade"]);
        assert_eq!(rows[2].description, "about base");
        assert!(rows[2].vmstate);
        assert_eq!(rows[3].snaptime, None);
        assert!(snapshot_rows(&list, None).iter().all(|r| !r.here));
        assert!(snapshot_rows(&[], Some("x")).is_empty());

        // Local `YYYY-MM-DD HH:MM`.
        let text = snap_time_text(1_734_000_000);
        assert_eq!(text.len(), 16, "{text}");
        for (i, c) in text.char_indices() {
            match i {
                4 | 7 => assert_eq!(c, '-', "{text}"),
                10 => assert_eq!(c, ' ', "{text}"),
                13 => assert_eq!(c, ':', "{text}"),
                _ => assert!(c.is_ascii_digit(), "{text}"),
            }
        }
        assert!(text.starts_with("2024-12-1"), "{text}");
    }

    #[test]
    fn confirm_copy_exact() {
        assert_eq!(
            rollback_text("web01", "pre-upgrade"),
            "Roll back web01 to pre-upgrade? Changes since that snapshot are lost."
        );
        assert_eq!(
            delete_text("pre-upgrade", "web01"),
            "Delete snapshot pre-upgrade of web01? This can't be undone."
        );
        assert_eq!(HERE_TEXT, "You are here");
        assert_eq!(INCLUDE_RAM, "Include RAM");
        assert_eq!(
            NAME_INVALID,
            "Use a letter first, then letters, digits, _ or -, up to 40 characters."
        );
    }

    #[test]
    fn include_ram_only_running_qemu() {
        assert!(include_ram_shown(GuestKind::Qemu, true));
        assert!(!include_ram_shown(GuestKind::Qemu, false));
        assert!(!include_ram_shown(GuestKind::Lxc, true));
        assert!(!include_ram_shown(GuestKind::Lxc, false));
    }

    mod gpui_tests {
        use std::cell::RefCell;
        use std::collections::BTreeMap;
        use std::rc::Rc;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        use gpui::{
            AppContext, Entity, Focusable, TestAppContext, VisualTestContext, WindowHandle,
        };
        use proxmox_api::test_support::{
            HttpRequest, HttpServer, Reply, ok, reply, self_signed, serve_http,
        };
        use proxmox_api::tls::Fingerprint;
        use proxmox_api::{MemorySecrets, Resource, SecretStore, Upid};

        use super::super::*;
        use crate::guest_detail::DetailKind;
        use crate::runtime;
        use crate::servers::{ServersEvent, SnapshotAction};
        use crate::settings::{ServerConfig, Settings};

        const CREATE: &str = "UPID:pve1:00001234:00005678:65000000:qmsnapshot:101:root@pam!xorp:";
        const ROLLBACK: &str = "UPID:pve1:00001234:00005679:65000001:qmrollback:101:root@pam!xorp:";
        const DELETE: &str =
            "UPID:pve1:00001234:0000567A:65000002:qmdelsnapshot:101:root@pam!xorp:";
        const SNAPSHOTS: &str = r#"{"data":[
            {"name":"pre-upgrade","snaptime":1734000000,"description":"Before the apt upgrade","vmstate":0,"parent":"base"},
            {"name":"base","snaptime":1733000000,"description":"Fresh install","vmstate":1},
            {"name":"current","digest":"abc","description":"You are here!","parent":"pre-upgrade"}
        ]}"#;

        struct Canned {
            /// What a snapshot call answers: a status line and body; the
            /// body's `{upid}` is the call's task.
            call: (String, String),
            /// Tracked tasks answer stopped (OK), else running.
            task_done: bool,
            /// `GET snapshot`'s body, if not [`SNAPSHOTS`].
            list: Option<String>,
        }

        impl Default for Canned {
            fn default() -> Self {
                Canned {
                    call: ("200 OK".into(), r#"{"data":"{upid}"}"#.into()),
                    task_done: false,
                    list: None,
                }
            }
        }

        fn answer(canned: &Mutex<Canned>, r: &HttpRequest) -> Reply {
            let canned = canned.lock().unwrap();
            let path = r.target.split('?').next().unwrap_or_default();
            let call = |upid: &str| {
                let (status, body) = &canned.call;
                reply(status, &body.replace("{upid}", upid))
            };
            if path.ends_with("/snapshot") && r.method == "GET" {
                ok(canned.list.as_deref().unwrap_or(SNAPSHOTS))
            } else if path.ends_with("/snapshot") && r.method == "POST" {
                call(CREATE)
            } else if path.ends_with("/rollback") && r.method == "POST" {
                call(ROLLBACK)
            } else if path.contains("/snapshot/") && r.method == "DELETE" {
                call(DELETE)
            } else if path.ends_with("/config") {
                ok(r#"{"data":{"digest":"d1","name":"web01","cores":2}}"#)
            } else if path.ends_with("/pending") {
                ok(r#"{"data":[]}"#)
            } else if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2,"agent":0}}"#)
            } else if path.ends_with("/version") {
                ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
            } else if path.ends_with("/cluster/resources") {
                ok(
                    r#"{"data":[{"id":"qemu/101","type":"qemu","node":"pve1","vmid":101,"name":"web01","status":"running","template":0}]}"#,
                )
            } else if path.ends_with("/cluster/status") || path.ends_with("/cluster/tasks") {
                ok(r#"{"data":[]}"#)
            } else if path.ends_with("/status") && path.contains("/tasks/") {
                let upid = path.split('/').rev().nth(1).unwrap_or_default();
                let upid = upid.replace("%3A", ":").replace("%21", "!");
                if canned.task_done {
                    ok(&format!(
                        r#"{{"data":{{"status":"stopped","exitstatus":"OK","upid":"{upid}"}}}}"#
                    ))
                } else {
                    ok(&format!(
                        r#"{{"data":{{"status":"running","upid":"{upid}"}}}}"#
                    ))
                }
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }

        struct Env {
            _dir: tempfile::TempDir,
            canned: Arc<Mutex<Canned>>,
            server: HttpServer,
            servers: Entity<Servers>,
            data: Entity<DetailData>,
        }

        fn env(canned: Canned, cx: &mut TestAppContext) -> Env {
            cx.update(crate::keymap::bind_keys);
            let leaf = self_signed(&["pve.test"]);
            let canned = Arc::new(Mutex::new(canned));
            let handler = canned.clone();
            let server = runtime::tokio().block_on(serve_http(&leaf, move |r| answer(&handler, r)));
            let mut config = ServerConfig {
                id: "s1".into(),
                label: "Lab".into(),
                host: "127.0.0.1".into(),
                port: server.addr.port(),
                token_id: "root@pam!xorp".into(),
                cert_sha256: None,
                cert_system_trusted: false,
                node_overrides: BTreeMap::new(),
                guests: BTreeMap::new(),
            };
            config.record_trust(Fingerprint::of_der(&leaf.cert), false);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("settings.json");
            let mut settings = Settings::default();
            settings.upsert_server(config);
            settings.save(&path).unwrap();
            let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
            let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
            cx.run_until_parked();
            let guest = Resource::Guest {
                kind: GuestKind::Qemu,
                vmid: 101,
                node: "pve1".into(),
                name: Some("web01".into()),
                status: "running".into(),
                template: false,
                cpu: None,
                maxcpu: None,
                mem: None,
                maxmem: None,
                memhost: None,
                disk: None,
                maxdisk: None,
                netin: None,
                netout: None,
            };
            servers.update(cx, |s, cx| {
                s.set_client_for_test("s1", cx);
                s.set_resources_for_test("s1", vec![guest], cx);
            });
            let data = {
                let servers = servers.clone();
                cx.new(|cx| {
                    DetailData::new(
                        servers,
                        "s1".into(),
                        101,
                        GuestKind::Qemu,
                        "pve1".into(),
                        cx,
                    )
                })
            };
            data.update(cx, |d, cx| d.set_visible(true, cx));
            Env {
                _dir: dir,
                canned,
                server,
                servers,
                data,
            }
        }

        impl Env {
            /// A window showing just the section, once the snapshots and
            /// the guest's status loaded.
            fn section(
                &self,
                cx: &mut TestAppContext,
            ) -> (WindowHandle<SnapshotsSection>, Entity<SnapshotsSection>) {
                let (servers, data) = (self.servers.clone(), self.data.clone());
                let window = cx.add_window(|_, cx| SnapshotsSection::new(servers, data, cx));
                let section = window.root(cx).unwrap();
                self.data
                    .update(cx, |d, cx| d.want(DetailKind::Snapshots, cx));
                wait(cx, "the snapshots", |cx| {
                    self.data
                        .read_with(cx, |d, _| d.snapshots.is_some() && d.status.is_some())
                });
                draw(window, cx);
                (window, section)
            }

            /// The snapshot calls sent so far: method and path.
            fn calls(&self) -> Vec<String> {
                self.server
                    .requests()
                    .iter()
                    .filter(|r| r.target.contains("/snapshot") && r.method != "GET")
                    .map(|r| format!("{} {}", r.method, r.target))
                    .collect()
            }

            fn bodies(&self) -> Vec<String> {
                self.server
                    .requests()
                    .iter()
                    .filter(|r| r.target.contains("/snapshot") && r.method != "GET")
                    .map(|r| String::from_utf8(r.body.clone()).unwrap())
                    .collect()
            }

            fn gets(&self, suffix: &str) -> usize {
                self.server
                    .requests()
                    .iter()
                    .filter(|r| r.method == "GET" && r.target.ends_with(suffix))
                    .count()
            }

            fn busy(&self, cx: &TestAppContext) -> bool {
                self.servers
                    .read_with(cx, |s, _| s.state("s1").unwrap().pending.contains(&101))
            }

            fn finish_tasks(&self, cx: &mut TestAppContext) {
                self.canned.lock().unwrap().task_done = true;
                let servers = self.servers.clone();
                wait(cx, "the task to end", |cx| {
                    servers.read_with(cx, |s, _| {
                        s.state("s1").unwrap().tracked.iter().all(|t| !t.running())
                    })
                });
            }

            fn stop(self, cx: &mut TestAppContext) {
                self.servers.update(cx, |s, cx| s.remove("s1", cx));
                cx.run_until_parked();
                runtime::tokio().block_on(self.server.stop());
            }
        }

        /// Runs GPUI until `done`, letting real requests on tokio answer.
        fn wait(
            cx: &mut TestAppContext,
            what: &str,
            mut done: impl FnMut(&mut TestAppContext) -> bool,
        ) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn draw<V: 'static>(window: WindowHandle<V>, cx: &mut TestAppContext) {
            cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }

        fn sent(section: &Entity<SnapshotsSection>, cx: &mut TestAppContext) {
            wait(cx, "the call", |cx| {
                section.read_with(cx, |s, _| s.sending.is_none())
            });
        }

        /// A second snapshot call on a guest with one in flight (or its
        /// task running) is refused and sends nothing.
        #[test]
        fn pending_blocks_second_action() {
            let mut cx = TestAppContext::single();
            let env = env(Canned::default(), &mut cx);
            let create = SnapshotAction::Create {
                name: "nightly".into(),
                description: String::new(),
                vmstate: false,
            };
            let first = env
                .servers
                .update(&mut cx, |s, cx| s.snapshot_action("s1", 101, create, cx));
            let first = first.expect("sent");
            assert!(env.busy(&cx));
            let second = env.servers.update(&mut cx, |s, cx| {
                s.snapshot_action(
                    "s1",
                    101,
                    SnapshotAction::Rollback {
                        name: "base".into(),
                    },
                    cx,
                )
            });
            assert_eq!(
                second.err().as_deref(),
                Some("An action on 101 is still running.")
            );
            let upid = Rc::new(RefCell::new(None));
            let got = upid.clone();
            cx.spawn(async move |_| *got.borrow_mut() = Some(first.await))
                .detach();
            wait(&mut cx, "the answer", |_| upid.borrow().is_some());
            let upid = upid.borrow_mut().take().unwrap();
            assert_eq!(upid, Ok(Upid(CREATE.into())));
            // The task owns the mark: still refused while it runs.
            assert!(env.busy(&cx));
            let third = env.servers.update(&mut cx, |s, cx| {
                s.snapshot_action(
                    "s1",
                    101,
                    SnapshotAction::Delete {
                        name: "base".into(),
                    },
                    cx,
                )
            });
            assert!(third.is_err());
            assert_eq!(env.calls().len(), 1, "{:?}", env.calls());
            assert!(env.calls()[0].starts_with("POST /api2/json/nodes/pve1/qemu/101/snapshot"));
            assert_eq!(
                env.servers
                    .read_with(&cx, |s, _| s.task_title("s1", &Upid(CREATE.into()))),
                "Snapshot web01"
            );
            env.stop(&mut cx);
        }

        /// Rollback asks first with Cancel focused: Enter there and Esc
        /// send nothing; Tab then Enter rolls back, as a tracked task with
        /// the guest busy, and its end reloads snapshots, status and config.
        #[test]
        fn rollback_needs_confirm_cancel_default() {
            let mut cx = TestAppContext::single();
            let env = env(Canned::default(), &mut cx);
            let (window, section) = env.section(&mut cx);
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            let ask = |vcx: &mut VisualTestContext| {
                section.update_in(vcx, |s, window, cx| {
                    s.ask(Ask::Rollback("base".into()), window, cx)
                });
                vcx.run_until_parked();
            };
            let confirming = |vcx: &mut VisualTestContext| {
                section.read_with(vcx, |s, _| s.confirming().map(str::to_owned))
            };

            ask(&mut vcx);
            assert_eq!(
                confirming(&mut vcx).as_deref(),
                Some("Roll back web01 to base? Changes since that snapshot are lost.")
            );
            let cancel = section.read_with(&vcx, |s, _| s.cancel_focus.clone());
            vcx.update(|window, _| assert!(cancel.is_focused(window), "Cancel focused"));
            vcx.simulate_keystrokes("enter");
            assert_eq!(confirming(&mut vcx), None, "Enter on Cancel cancels");
            assert!(!env.busy(&cx), "Enter on default focus sends nothing");
            assert!(env.calls().is_empty());

            ask(&mut vcx);
            vcx.simulate_keystrokes("escape");
            assert_eq!(confirming(&mut vcx), None, "Esc cancels");
            assert!(!env.busy(&cx));
            assert!(env.calls().is_empty());

            ask(&mut vcx);
            vcx.simulate_keystrokes("tab");
            let confirm = section.read_with(&vcx, |s, _| s.confirm_focus.clone());
            vcx.update(|window, _| assert!(confirm.is_focused(window)));
            let (status, config) = (env.gets("/status/current"), env.gets("/config"));
            vcx.simulate_keystrokes("enter");
            assert_eq!(confirming(&mut vcx), None);
            assert!(env.busy(&cx), "busy while the call is out");
            sent(&section, &mut cx);
            assert_eq!(
                env.calls(),
                vec!["POST /api2/json/nodes/pve1/qemu/101/snapshot/base/rollback".to_owned()]
            );
            let upid = Upid(ROLLBACK.into());
            assert!(
                env.servers
                    .read_with(&cx, |s, _| s.task_running("s1", &upid))
            );
            assert!(env.busy(&cx), "busy until its task ends");
            assert_eq!(
                env.servers.read_with(&cx, |s, _| s.task_title("s1", &upid)),
                "Roll back web01"
            );
            // Busy: no other action is offered.
            section.update_in(&mut vcx, |s, window, cx| {
                s.ask(Ask::Delete("base".into()), window, cx);
                assert_eq!(s.confirming(), None, "refused while busy");
                assert!(!s.can_take(cx));
            });

            let snapshots = env.gets("/snapshot");
            env.finish_tasks(&mut cx);
            wait(&mut cx, "the reload", |_| {
                env.gets("/snapshot") > snapshots
                    && env.gets("/status/current") > status
                    && env.gets("/config") > config
            });
            draw(window, &mut cx);
            env.stop(&mut cx);
        }

        /// Task 10: a confirm whose snapshot a reload no longer lists (it
        /// was deleted elsewhere) goes, the section takes focus back, and
        /// the rows' actions are offered again.
        #[test]
        fn reload_without_its_snapshot_drops_the_confirm() {
            let mut cx = TestAppContext::single();
            let env = env(Canned::default(), &mut cx);
            let (window, section) = env.section(&mut cx);
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            section.update_in(&mut vcx, |s, window, cx| {
                s.ask(Ask::Delete("pre-upgrade".into()), window, cx)
            });
            vcx.run_until_parked();
            assert!(section.read_with(&vcx, |s, _| s.confirming().is_some()));

            env.canned.lock().unwrap().list = Some(
                r#"{"data":[
                    {"name":"base","snaptime":1733000000,"description":"","vmstate":1},
                    {"name":"current","parent":"base"}
                ]}"#
                .into(),
            );
            let snapshots = env.gets("/snapshot");
            env.data.update(&mut cx, |d, cx| d.refresh_all(cx));
            wait(&mut cx, "the reload", |cx| {
                env.gets("/snapshot") > snapshots
                    && env.data.read_with(cx, |d, _| {
                        d.snapshots.as_ref().is_some_and(|(l, _)| l.len() == 1)
                    })
            });
            draw(window, &mut cx);
            assert_eq!(
                section.read_with(&vcx, |s, _| s.confirming().map(str::to_owned)),
                None
            );
            let focus = section.read_with(&vcx, |s, _| s.focus_handle.clone());
            vcx.update(|window, _| assert!(focus.is_focused(window), "section focused"));
            // The rows' actions work again.
            section.update_in(&mut vcx, |s, window, cx| {
                s.ask(Ask::Rollback("base".into()), window, cx);
                assert!(s.confirming().is_some());
            });
            env.stop(&mut cx);
        }

        /// Delete asks first with Cancel focused too; confirmed, it sends
        /// the DELETE and its end reloads the list.
        #[test]
        fn delete_needs_confirm_cancel_default() {
            let mut cx = TestAppContext::single();
            let env = env(Canned::default(), &mut cx);
            let (window, section) = env.section(&mut cx);
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            let ask = |vcx: &mut VisualTestContext| {
                section.update_in(vcx, |s, window, cx| {
                    s.ask(Ask::Delete("pre-upgrade".into()), window, cx)
                });
                vcx.run_until_parked();
            };
            ask(&mut vcx);
            assert_eq!(
                section.read_with(&vcx, |s, _| s.confirming().map(str::to_owned)),
                Some("Delete snapshot pre-upgrade of web01? This can't be undone.".to_owned())
            );
            vcx.simulate_keystrokes("enter");
            assert!(!env.busy(&cx), "Enter on default focus sends nothing");
            assert!(env.calls().is_empty());
            ask(&mut vcx);
            vcx.simulate_keystrokes("escape");
            assert!(!env.busy(&cx), "Esc sends nothing");
            assert!(env.calls().is_empty());
            ask(&mut vcx);
            vcx.simulate_keystrokes("shift-tab enter");
            sent(&section, &mut cx);
            assert_eq!(
                env.calls(),
                vec!["DELETE /api2/json/nodes/pve1/qemu/101/snapshot/pre-upgrade".to_owned()]
            );
            let snapshots = env.gets("/snapshot");
            env.finish_tasks(&mut cx);
            wait(&mut cx, "the reload", |_| env.gets("/snapshot") > snapshots);
            draw(window, &mut cx);
            env.stop(&mut cx);
        }

        /// The name is checked as typed; Take sends the name, description
        /// and RAM (offered for this running VM), then empties the form.
        #[test]
        fn take_snapshot_form() {
            let mut cx = TestAppContext::single();
            let env = env(Canned::default(), &mut cx);
            let (window, section) = env.section(&mut cx);
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            let (name, description) =
                section.read_with(&vcx, |s, _| (s.name.clone(), s.description.clone()));
            let typed = |vcx: &mut VisualTestContext, input: &Entity<TextInput>, text: &str| {
                vcx.update(|window, cx| window.focus(&input.focus_handle(cx), cx));
                vcx.simulate_keystrokes("cmd-a backspace");
                vcx.simulate_input(text);
            };
            let state = |vcx: &mut VisualTestContext| {
                section.read_with(vcx, |s, cx| (s.name_message(cx), s.can_take(cx)))
            };
            assert_eq!(state(&mut vcx), (None, false), "empty: off, no error");
            typed(&mut vcx, &name, "1st");
            assert_eq!(state(&mut vcx), (Some(NAME_INVALID), false));
            typed(&mut vcx, &name, "base");
            assert_eq!(state(&mut vcx), (Some(NAME_TAKEN), false));
            typed(&mut vcx, &name, "pre-x");
            assert_eq!(state(&mut vcx), (None, true));
            typed(&mut vcx, &description, "Before x");
            section.update(&mut vcx, |s, cx| {
                assert!(s.ram_offered(cx));
                assert!(!s.include_ram, "off by default");
                s.toggle_ram(cx);
                s.take(cx);
            });
            assert!(!section.read_with(&vcx, |s, cx| s.can_take(cx)), "busy");
            sent(&section, &mut cx);
            assert_eq!(
                env.bodies(),
                vec!["snapname=pre-x&description=Before+x&vmstate=1".to_owned()]
            );
            draw(window, &mut cx);
            assert_eq!(name.read_with(&cx, |i, _| i.text().to_owned()), "");
            assert_eq!(description.read_with(&cx, |i, _| i.text().to_owned()), "");
            assert!(!section.read_with(&cx, |s, _| s.include_ram));
            env.stop(&mut cx);
        }

        /// In the tab: ⌥3 shows the section; its confirm's Enter (Cancel
        /// focused) and Esc stay inside it and send nothing.
        #[test]
        fn tab_shows_snapshots_and_confirm_keys() {
            let mut cx = TestAppContext::single();
            let env = env(Canned::default(), &mut cx);
            let (servers, data) = (env.servers.clone(), env.data.clone());
            let window =
                cx.add_window(|_, cx| crate::guest_detail::GuestDetail::new(servers, data, cx));
            let detail = window.root(&mut cx).unwrap();
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            let tab_focus = detail.read_with(&vcx, |d, cx| d.focus_handle(cx));
            vcx.update(|window, cx| window.focus(&tab_focus, cx));
            vcx.simulate_keystrokes("alt-3");
            let section = detail.read_with(&vcx, |d, _| d.snapshots().cloned());
            let section = section.expect("made on first show");
            wait(&mut cx, "the snapshots", |cx| {
                section.read_with(cx, |s, cx| s.rows(cx).len() == 2)
            });
            draw(window, &mut cx);
            let rows = section.read_with(&cx, |s, cx| s.rows(cx));
            assert_eq!(rows[0].name, "pre-upgrade");
            assert!(rows[0].here);
            section.update_in(&mut vcx, |s, window, cx| {
                s.ask(Ask::Delete("base".into()), window, cx)
            });
            vcx.simulate_keystrokes("enter");
            assert!(section.read_with(&vcx, |s, _| s.confirming().is_none()));
            assert!(!env.busy(&cx), "Enter on default focus sends nothing");
            section.update_in(&mut vcx, |s, window, cx| {
                s.ask(Ask::Rollback("base".into()), window, cx)
            });
            vcx.simulate_keystrokes("escape");
            assert!(section.read_with(&vcx, |s, _| s.confirming().is_none()));
            assert!(!env.busy(&cx), "Esc sends nothing");
            assert!(env.calls().is_empty());
            draw(window, &mut cx);
            env.stop(&mut cx);
        }

        /// A call the server refuses clears the busy mark and says why (the
        /// workspace's notice, as for power actions); the list stays.
        #[test]
        fn failed_call_clears_busy_keeps_list() {
            let mut cx = TestAppContext::single();
            let env = env(
                Canned {
                    call: (
                        "500 snapshot feature is not available".into(),
                        r#"{"data":null}"#.into(),
                    ),
                    ..Canned::default()
                },
                &mut cx,
            );
            let events = Rc::new(RefCell::new(Vec::new()));
            let seen = events.clone();
            cx.update(|cx| {
                cx.subscribe(&env.servers, move |_, e: &ServersEvent, _| {
                    seen.borrow_mut().push(e.clone())
                })
                .detach()
            });
            let (window, section) = env.section(&mut cx);
            let mut vcx = VisualTestContext::from_window(window.into(), &cx);
            section.update_in(&mut vcx, |s, window, cx| {
                s.ask(Ask::Rollback("base".into()), window, cx)
            });
            vcx.simulate_keystrokes("tab enter");
            sent(&section, &mut cx);
            assert_eq!(env.calls().len(), 1);
            assert!(!env.busy(&cx), "the mark is cleared");
            assert!(events.borrow().iter().any(|e| matches!(
                e,
                ServersEvent::ActionFailed { vmid: 101, message, .. }
                    if message.contains("snapshot feature is not available")
            )));
            assert!(env.data.read_with(&cx, |d, _| d.snapshots.is_some()));
            assert!(section.read_with(&cx, |s, cx| s.rows(cx).len() == 2));
            draw(window, &mut cx);
            env.stop(&mut cx);
        }
    }
}
