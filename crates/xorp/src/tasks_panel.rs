//! The tasks panel at the bottom of the window: a one-row strip (the newest
//! running task with its elapsed time, or "No running tasks") and, when
//! expanded (⌘J or a click on the strip), the merged task list
//! ([`crate::tasks::merge_tasks`]).
//!
//! It observes [`Servers`] and rebuilds its rows on every change, notifying
//! only when they changed. A one-second clock redraws only when the
//! time-dependent text it would draw ([`drawn_text`]) differs from what was
//! last drawn: elapsed times are in whole minutes past the first, and the
//! spinner turns only for tasks Xorp started, so a long backup redraws the
//! window once a minute. The workspace embeds it cached at a fixed height, so
//! the workspace's other re-renders don't re-render it.
//!
//! Keys act only while it has focus (the `TasksPanel` context): ↑ ↓ move,
//! Enter opens or closes a failed row's log tail (fetched on demand for
//! tasks Xorp didn't start), Esc emits [`TasksPanelEvent::Escape`] (the
//! workspace focuses the active pane). A click on a row selects it (and
//! opens or closes a failed row's log).

use std::collections::HashSet;
use std::ops::Range;
use std::time::{Duration, UNIX_EPOCH};

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, ScrollStrategy,
    StatefulInteractiveElement, Styled, Subscription, Task, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder, px, uniform_list,
};

use crate::keymap::{TASKS_CONTEXT, TasksDown, TasksEnter, TasksEscape, TasksUp};
use crate::servers::Servers;
use crate::sidebar::local_hh_mm;
use crate::tasks::{
    LIMIT, Line, ServerTasks, TaskRow, TaskState, display_lines, drawn_text, elapsed, merge_tasks,
    spinner, split_rows, strip_text, unix_now,
};
use crate::theme::TerminalTheme;

/// The strip's height: the whole panel while collapsed.
pub const STRIP_HEIGHT: f32 = 26.;
pub const ROW_HEIGHT: f32 = 22.;
/// How often the clock checks whether the drawn times changed.
const CLOCK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TasksPanelEvent {
    /// The strip was clicked: expand or collapse.
    Toggle,
    /// Esc: give focus back.
    Escape,
}

pub struct TasksPanel {
    servers: Entity<Servers>,
    focus_handle: FocusHandle,
    /// The listed rows, at most [`LIMIT`].
    rows: Vec<TaskRow>,
    /// Every running row, listed or not: the strip's.
    running: Vec<TaskRow>,
    /// [`drawn_text`] as last rendered.
    drawn: String,
    /// What the list draws: rows and open log lines.
    lines: Vec<Line>,
    /// The failed rows whose log is open, by UPID.
    open: HashSet<String>,
    /// The selected row's UPID.
    selected: Option<String>,
    expanded: bool,
    scroll: UniformListScrollHandle,
    theme: TerminalTheme,
    _observe: Subscription,
    _clock: Task<()>,
}

impl EventEmitter<TasksPanelEvent> for TasksPanel {}

impl TasksPanel {
    pub fn new(servers: Entity<Servers>, expanded: bool, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&servers, |panel, _, cx| panel.refresh(cx));
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CLOCK).await;
                let alive = this.update(cx, |panel, cx| {
                    // Not drawn without a server: nothing to keep current.
                    let has_servers = panel.servers.read(cx).iter().next().is_some();
                    if has_servers && panel.drawn_text(unix_now()) != panel.drawn {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut panel = TasksPanel {
            servers,
            focus_handle: cx.focus_handle(),
            rows: Vec::new(),
            running: Vec::new(),
            drawn: String::new(),
            lines: Vec::new(),
            open: HashSet::new(),
            selected: None,
            expanded,
            scroll: UniformListScrollHandle::new(),
            theme: TerminalTheme::default_dark(),
            _observe: observe,
            _clock: clock,
        };
        panel.refresh(cx);
        panel.drawn = panel.drawn_text(unix_now());
        panel
    }

    pub fn rows(&self) -> &[TaskRow] {
        &self.rows
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    pub fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.expanded != expanded {
            self.expanded = expanded;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Rebuilds the rows from the servers.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let servers = self.servers.read(cx);
        let sources: Vec<ServerTasks<'_>> = servers
            .iter()
            .map(|s| ServerTasks {
                id: &s.config.id,
                label: &s.config.label,
                tasks: &s.tasks,
                tracked: &s.tracked,
                logs: &s.logs,
            })
            .collect();
        let all = merge_tasks(
            &sources,
            &|id, vmid| servers.guest_name(id, vmid),
            usize::MAX,
        );
        let (rows, running) = split_rows(all, LIMIT);
        if rows != self.rows || running != self.running {
            self.rows = rows;
            self.running = running;
            let rows = &self.rows;
            self.open.retain(|u| rows.iter().any(|r| r.upid.0 == *u));
            self.rebuild_lines();
            // What the render this asks for draws, so the clock doesn't
            // ask again before it (or ever, if the panel isn't drawn).
            self.drawn = self.drawn_text(unix_now());
            cx.notify();
        }
    }

    fn drawn_text(&self, now: i64) -> String {
        drawn_text(&self.running, &self.rows, self.expanded, now)
    }

    fn rebuild_lines(&mut self) {
        self.lines = display_lines(&self.rows, &self.open);
    }

    fn selected_row(&self) -> Option<usize> {
        let upid = self.selected.as_ref()?;
        self.rows.iter().position(|r| r.upid.0 == *upid)
    }

    /// The line index of row `row`.
    fn line_of(&self, row: usize) -> Option<usize> {
        self.lines.iter().position(|l| *l == Line::Task(row))
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get(row) {
            self.selected = Some(r.upid.0.clone());
            if let Some(line) = self.line_of(row) {
                self.scroll.scroll_to_item(line, ScrollStrategy::Nearest);
            }
            cx.notify();
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let row = match (self.selected_row(), down) {
            (None, _) => 0,
            (Some(i), true) => (i + 1).min(last),
            (Some(i), false) => i.saturating_sub(1),
        };
        self.select(row, cx);
    }

    fn enter(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self.selected_row() {
            self.toggle_log(row, cx);
        }
    }

    /// Opens or closes failed row `row`'s log; opening one not fetched yet
    /// asks for it.
    fn toggle_log(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(r) = self
            .rows
            .get(row)
            .filter(|r| matches!(r.state, TaskState::Failed(_)))
        else {
            return;
        };
        if !self.open.remove(&r.upid.0) {
            self.open.insert(r.upid.0.clone());
            if r.needs_log() {
                let (server, node, upid) = (r.server.clone(), r.node.clone(), r.upid.clone());
                self.servers
                    .update(cx, |s, cx| s.want_log(&server, &node, &upid, cx));
            }
        }
        self.rebuild_lines();
        cx.notify();
    }

    fn row_down(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        self.select(row, cx);
        self.toggle_log(row, cx);
    }

    fn state_color(&self, state: &TaskState) -> Hsla {
        let t = &self.theme;
        match state {
            TaskState::Running => t.ansi[4],
            TaskState::Ok => t.ansi[2],
            TaskState::Warnings(_) => t.ansi[3],
            TaskState::Failed(_) => t.ansi[1],
            TaskState::Unknown => t.ansi[8],
        }
    }

    fn render_lines(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let focused = self.focus_handle.contains_focused(window, cx);
        let selected = self.selected_row();
        let theme = self.theme.clone();
        let muted = theme.ansi[8];
        let now = unix_now();
        range
            .filter_map(|i| {
                let line = self.lines.get(i)?;
                let (row_i, log_text) = match line {
                    Line::Task(r) => (*r, None),
                    Line::Log { row, text } => (*row, Some(text.clone())),
                };
                let row = self.rows.get(row_i)?;
                let base = div()
                    .id(("task-line", i))
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .text_size(px(12.))
                    .whitespace_nowrap()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |p, _, window, cx| p.row_down(row_i, window, cx)),
                    );
                if let Some(text) = log_text {
                    return Some(
                        base.pl(px(34.))
                            .text_size(px(11.))
                            .text_color(muted)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(text),
                            )
                            .into_any_element(),
                    );
                }
                let is_selected = selected == Some(row_i);
                let failed = matches!(row.state, TaskState::Failed(_));
                let disclosure = if !failed {
                    ""
                } else if self.open.contains(&row.upid.0) {
                    "▾"
                } else {
                    "▸"
                };
                let start = local_hh_mm(UNIX_EPOCH + Duration::from_secs(row.start.max(0) as u64));
                let duration = match (row.duration, row.state.running()) {
                    (_, true) => elapsed(now - row.start),
                    (Some(d), false) => elapsed(d),
                    (None, false) => String::new(),
                };
                let cell = |w: f32| div().flex_none().w(px(w)).overflow_hidden().text_ellipsis();
                let item = base
                    .text_color(theme.foreground)
                    .when(is_selected, |d| {
                        d.bg(if focused {
                            theme.selection
                        } else {
                            theme.selection.opacity(0.5)
                        })
                    })
                    .when(!is_selected, |d| {
                        d.hover(|s| s.bg(theme.selection.opacity(0.3)))
                    })
                    .child(
                        cell(10.)
                            .text_size(px(9.))
                            .text_color(theme.ansi[4])
                            .when(row.ours, |d| d.child("●")),
                    )
                    .children(
                        row.server_label
                            .clone()
                            .map(|l| cell(90.).text_color(muted).child(l)),
                    )
                    // Wide enough for "Delete snapshot of".
                    .child(cell(120.).child(row.kind.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(80.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(row.target.clone()),
                    )
                    .child(cell(130.).text_color(muted).child(row.user.clone()))
                    .child(cell(44.).text_color(muted).child(start))
                    .child(cell(64.).text_color(muted).child(duration))
                    .child(
                        cell(240.)
                            .flex()
                            .gap(px(4.))
                            .text_color(self.state_color(&row.state))
                            .child(div().flex_none().w(px(10.)).child(disclosure))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(row.state.label()),
                            ),
                    );
                Some(item.into_any_element())
            })
            .collect()
    }

    fn strip(&self, now: i64, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = &self.theme;
        let muted = theme.ansi[8];
        let running = !self.running.is_empty();
        let frame = spinner(&self.running, now);
        div()
            .id("tasks-strip")
            .flex_none()
            .h(px(STRIP_HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .text_size(px(12.))
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection.opacity(0.3)))
            .on_click(cx.listener(|_, _, _, cx| cx.emit(TasksPanelEvent::Toggle)))
            .child(
                div()
                    .flex_none()
                    .text_color(muted)
                    .text_size(px(10.))
                    .child(if self.expanded { "▾" } else { "▴" }),
            )
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Tasks"),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(12.))
                    .text_color(theme.ansi[4])
                    .when_some(frame, |d, frame| d.child(frame)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(if running { theme.foreground } else { muted })
                    .child(strip_text(&self.running, now)),
            )
            .child(div().flex_none().text_color(muted).child("⌘J"))
    }
}

impl Focusable for TasksPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for TasksPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let bg = theme.ansi[0].opacity(0.6).blend(theme.background);
        let now = unix_now();
        self.drawn = self.drawn_text(now);
        let list = self.expanded.then(|| {
            if self.rows.is_empty() {
                div()
                    .flex_1()
                    .px(px(14.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(theme.ansi[8])
                    .child("No tasks")
                    .into_any_element()
            } else {
                uniform_list(
                    "task-lines",
                    self.lines.len(),
                    cx.processor(Self::render_lines),
                )
                .track_scroll(&self.scroll)
                .flex_1()
                .into_any_element()
            }
        });
        div()
            .id("tasks-panel")
            .key_context(TASKS_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|p, _: &TasksUp, _, cx| p.step(false, cx)))
            .on_action(cx.listener(|p, _: &TasksDown, _, cx| p.step(true, cx)))
            .on_action(cx.listener(|p, _: &TasksEnter, _, cx| p.enter(cx)))
            .on_action(cx.listener(|_, _: &TasksEscape, _, cx| cx.emit(TasksPanelEvent::Escape)))
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(bg)
            .border_t_1()
            .border_color(theme.selection.opacity(0.6))
            .text_color(theme.foreground)
            .child(self.strip(now, cx))
            .children(list)
    }
}

#[cfg(test)]
mod view_tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{AppContext, TestAppContext};
    use proxmox_api::{MemorySecrets, SecretStore, TaskSummary, Upid};

    use super::*;
    use crate::servers::TaskLog;
    use crate::settings::{ServerConfig, Settings};

    /// ↓ selects, Enter on a failed row opens its log (asking the server
    /// for it), Esc hands focus back.
    #[test]
    fn keys_open_a_failed_log_and_escape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(ServerConfig {
            id: "s1".into(),
            label: "Lab".into(),
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: Default::default(),
            guests: Default::default(),
        });
        settings.save(&path).unwrap();
        let mut cx = TestAppContext::single();
        cx.update(crate::keymap::bind_keys);
        // No secret stored: it never connects anywhere.
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        let upid = Upid("UPID:pve1:1:2:67A2F000:qmstop:102:root@pam:".into());
        let failed = TaskSummary {
            upid: upid.clone(),
            node: "pve1".into(),
            kind: "qmstop".into(),
            id: Some("102".into()),
            user: "root@pam".into(),
            starttime: 0x67A2_F000,
            endtime: Some(0x67A2_F001),
            status: Some("unable to stop".into()),
        };
        servers.update(&mut cx, |s, cx| {
            s.set_tasks_for_test("s1", vec![failed], cx)
        });
        let window = cx.add_window(|_, cx| TasksPanel::new(servers.clone(), true, cx));
        let view = window.root(&mut cx).unwrap();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&view, move |_, e: &TasksPanelEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        cx.run_until_parked();
        assert_eq!(view.read_with(&cx, |p, _| p.rows().len()), 1);
        window
            .update(&mut cx, |p, window, cx| p.focus(window, cx))
            .unwrap();

        cx.simulate_keystrokes(window.into(), "down enter");
        cx.run_until_parked();
        servers.read_with(&cx, |s, _| {
            assert_eq!(
                s.state("s1").unwrap().logs.get(&upid.0),
                Some(&TaskLog::Loading),
                "asked for, waiting for the server"
            );
        });
        view.read_with(&cx, |p, _| {
            assert_eq!(
                p.lines(),
                &[
                    Line::Task(0),
                    Line::Log {
                        row: 0,
                        text: "Loading log…".into()
                    }
                ]
            );
        });
        cx.simulate_keystrokes(window.into(), "enter");
        assert_eq!(view.read_with(&cx, |p, _| p.lines().len()), 1, "closed");

        cx.simulate_keystrokes(window.into(), "escape");
        assert_eq!(events.borrow().as_slice(), &[TasksPanelEvent::Escape]);
    }

    /// With no server the panel isn't drawn: its clock never asks for a
    /// redraw, before a first render or after.
    #[test]
    fn clock_is_quiet_without_servers() {
        let mut cx = TestAppContext::single();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(None, store, cx));
        let panel = cx.new(|cx| TasksPanel::new(servers.clone(), false, cx));
        let notified = Rc::new(RefCell::new(0));
        let count = notified.clone();
        cx.update(|cx| {
            cx.observe(&panel, move |_, _| *count.borrow_mut() += 1)
                .detach()
        });
        cx.executor().advance_clock(CLOCK * 5);
        cx.run_until_parked();
        assert_eq!(*notified.borrow(), 0);
    }
}
