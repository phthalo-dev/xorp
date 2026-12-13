//! The tasks panel's rows, pure: the servers' `/cluster/tasks` lists merged
//! with the tasks Xorp started and follows ([`TrackedTask`]), the strip's
//! one line and the completion notice's text.
//!
//! A task is one row however many sources mention it (de-duplicated by
//! UPID). A tracked task's status wins over the cluster list's, except that
//! one Xorp gave up on (unknown outcome) takes the list's end if it has one.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use proxmox_api::{TaskSummary, Upid};

use crate::servers::{TaskLog, TaskOutcome, TrackedTask};

/// The most rows the panel lists.
pub const LIMIT: usize = 50;
/// The strip's text with nothing running.
pub const IDLE_TEXT: &str = "No running tasks";
/// A task whose end Xorp never saw.
pub const UNKNOWN_TEXT: &str = "Status unknown";

/// How a row's task stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Ok,
    /// Succeeded with warnings: the exit status (`WARNINGS: n`).
    Warnings(String),
    /// The exit status.
    Failed(String),
    /// Ended, but how is not known.
    Unknown,
}

impl TaskState {
    /// From a `/cluster/tasks` entry: running until it has an end time or
    /// a status other than `running`.
    pub fn of_summary(t: &TaskSummary) -> TaskState {
        match (t.endtime, t.status.as_deref()) {
            (None, None | Some("running")) => TaskState::Running,
            (_, Some("OK")) => TaskState::Ok,
            (_, Some(w)) if w.starts_with("WARNINGS") => TaskState::Warnings(w.to_owned()),
            (_, Some(other)) => TaskState::Failed(other.to_owned()),
            (Some(_), None) => TaskState::Unknown,
        }
    }

    pub fn of_outcome(outcome: &TaskOutcome) -> TaskState {
        match outcome {
            TaskOutcome::Running => TaskState::Running,
            TaskOutcome::Ok => TaskState::Ok,
            TaskOutcome::Warnings(w) => TaskState::Warnings(w.clone()),
            TaskOutcome::Failed(e) => TaskState::Failed(e.clone()),
            TaskOutcome::Unknown => TaskState::Unknown,
        }
    }

    pub fn running(&self) -> bool {
        *self == TaskState::Running
    }

    /// The status column's text.
    pub fn label(&self) -> String {
        match self {
            TaskState::Running => "running".to_owned(),
            TaskState::Ok => "OK".to_owned(),
            TaskState::Warnings(w) => format!("OK · {w}"),
            TaskState::Failed(e) => format!("failed: {e}"),
            TaskState::Unknown => UNKNOWN_TEXT.to_owned(),
        }
    }
}

/// One task as the panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    /// The server's id.
    pub server: String,
    /// The server's label, only when there is more than one server.
    pub server_label: Option<String>,
    pub node: String,
    pub upid: Upid,
    /// The task type, shortened for power actions (`qmstart` is `start`)
    /// and worded for snapshot tasks (`Roll back`); see [`title_parts`].
    pub kind: String,
    /// `{vmid} {name}`, the worker id, or the node; a snapshot task's
    /// guest name (else VMID).
    pub target: String,
    pub user: String,
    /// Unix seconds.
    pub start: i64,
    /// Seconds, once it ended.
    pub duration: Option<i64>,
    pub state: TaskState,
    /// Xorp started it (this run).
    pub ours: bool,
    /// The log's last lines, once fetched.
    pub log_tail: Vec<String>,
    /// The log is being fetched.
    pub log_loading: bool,
    /// Fetching the log failed (`log_tail` says why); opening the row
    /// again retries.
    pub log_failed: bool,
}

impl TaskRow {
    /// Opening this row should ask for its log: it failed, and its log is
    /// neither loaded nor loading (or the last fetch failed).
    pub fn needs_log(&self) -> bool {
        matches!(self.state, TaskState::Failed(_))
            && (self.log_failed || (self.log_tail.is_empty() && !self.log_loading))
    }
}

/// One server's task sources.
pub struct ServerTasks<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub tasks: &'a [TaskSummary],
    pub tracked: &'a [TrackedTask],
    pub logs: &'a HashMap<String, TaskLog>,
}

/// `qmstart` and `vzstart` are `start`, and so on for the power actions;
/// other types as they are.
pub fn kind_label(kind: &str) -> &str {
    match kind {
        "qmstart" | "vzstart" => "start",
        "qmshutdown" | "vzshutdown" => "shutdown",
        "qmstop" | "vzstop" => "stop",
        "qmreboot" | "vzreboot" => "reboot",
        other => other,
    }
}

/// A task's kind and target columns, which read as its title together
/// (`{kind} {target}`): the power actions' short kinds with `{vmid}
/// {name}`; the snapshot tasks as `Snapshot web01`, `Roll back web01` and
/// `Delete snapshot of web01` (the guest's name, else its VMID); other
/// types as they are.
pub fn title_parts(
    server: &str,
    node: &str,
    kind: &str,
    id: Option<&str>,
    names: &dyn Fn(&str, u32) -> Option<String>,
) -> (String, String) {
    let snapshot = match kind {
        "qmsnapshot" | "vzsnapshot" => Some("Snapshot"),
        "qmrollback" | "vzrollback" => Some("Roll back"),
        "qmdelsnapshot" | "vzdelsnapshot" => Some("Delete snapshot of"),
        _ => None,
    };
    match (snapshot, id) {
        (Some(title), Some(id)) => {
            let name = id.parse::<u32>().ok().and_then(|vmid| names(server, vmid));
            (title.to_owned(), name.unwrap_or_else(|| id.to_owned()))
        }
        _ => (kind_label(kind).to_owned(), target(server, node, id, names)),
    }
}

/// `{vmid} {name}` for a guest id with a known name, the id as it is
/// otherwise, and the node when there is no id.
pub fn target(
    server: &str,
    node: &str,
    id: Option<&str>,
    names: &dyn Fn(&str, u32) -> Option<String>,
) -> String {
    let Some(id) = id else {
        return node.to_owned();
    };
    match id.parse::<u32>().ok().and_then(|vmid| names(server, vmid)) {
        Some(name) => format!("{id} {name}"),
        None => id.to_owned(),
    }
}

/// The row for `/cluster/tasks` entry `t`.
fn summary_row(
    server: &ServerTasks<'_>,
    t: &TaskSummary,
    names: &dyn Fn(&str, u32) -> Option<String>,
) -> TaskRow {
    let (kind, target) = title_parts(server.id, &t.node, &t.kind, t.id.as_deref(), names);
    TaskRow {
        server: server.id.to_owned(),
        server_label: None,
        node: t.node.clone(),
        upid: t.upid.clone(),
        kind,
        target,
        user: t.user.clone(),
        start: t.starttime,
        duration: t.endtime.map(|end| (end - t.starttime).max(0)),
        state: TaskState::of_summary(t),
        ours: false,
        log_tail: Vec::new(),
        log_loading: false,
        log_failed: false,
    }
}

/// Tracked task `t` over its list entry's row, if it has one: the tracked
/// status wins, unless Xorp gave up on it and the list saw it end.
fn tracked_row(
    server: &ServerTasks<'_>,
    t: &TrackedTask,
    listed: Option<TaskRow>,
    names: &dyn Fn(&str, u32) -> Option<String>,
) -> TaskRow {
    let state = TaskState::of_outcome(&t.outcome);
    let mut row = listed.unwrap_or_else(|| {
        let vmid = t.vmid.map(|v| v.to_string());
        let start = t.upid.starttime().unwrap_or_else(|| unix(t.started));
        let (kind, target) = title_parts(
            server.id,
            &t.node,
            t.upid.kind().unwrap_or("task"),
            vmid.as_deref().or_else(|| t.upid.id()),
            names,
        );
        TaskRow {
            server: server.id.to_owned(),
            server_label: None,
            node: t.node.clone(),
            upid: t.upid.clone(),
            kind,
            target,
            user: t.upid.user().unwrap_or_default().to_owned(),
            start,
            duration: None,
            state: TaskState::Running,
            ours: true,
            log_tail: Vec::new(),
            log_loading: false,
            log_failed: false,
        }
    });
    row.ours = true;
    let list_ended = !row.state.running() && row.state != TaskState::Unknown;
    if !(state == TaskState::Unknown && list_ended) {
        if state.running() {
            row.duration = None;
        } else if row.duration.is_none() {
            // Not in the list yet: as timed here.
            row.duration = t.finished.map(|end| {
                end.duration_since(t.started)
                    .map_or(0, |d| d.as_secs() as i64)
            });
        }
        row.state = state;
    }
    if !t.log_tail.is_empty() {
        row.log_tail = t.log_tail.clone();
    }
    row
}

/// The rows for all servers: Xorp's running tasks first, then the rest,
/// newest first; at most `limit`.
pub fn merge_tasks(
    servers: &[ServerTasks<'_>],
    names: &dyn Fn(&str, u32) -> Option<String>,
    limit: usize,
) -> Vec<TaskRow> {
    let many = servers.len() > 1;
    let mut rows = Vec::new();
    for server in servers {
        let mut listed: Vec<TaskRow> = Vec::with_capacity(server.tasks.len());
        let mut seen: HashSet<&str> = HashSet::new();
        for t in server.tasks {
            // A list repeating a UPID shows it once.
            if seen.insert(&t.upid.0) {
                listed.push(summary_row(server, t, names));
            }
        }
        for t in server.tracked {
            let at = listed.iter().position(|r| r.upid == t.upid);
            let row = tracked_row(server, t, at.map(|i| listed.remove(i)), names);
            listed.push(row);
        }
        for row in &mut listed {
            if row.log_tail.is_empty() {
                match server.logs.get(&row.upid.0) {
                    Some(TaskLog::Lines(lines)) => row.log_tail = lines.clone(),
                    Some(TaskLog::Failed(e)) => {
                        row.log_tail = vec![format!("Couldn't load the log: {e}")];
                        row.log_failed = true;
                    }
                    Some(TaskLog::Loading) => row.log_loading = true,
                    None => {}
                }
            }
            if many {
                row.server_label = Some(server.label.to_owned());
            }
        }
        rows.extend(listed);
    }
    rows.sort_by(|a, b| {
        let first = |r: &TaskRow| r.ours && r.state.running();
        first(b)
            .cmp(&first(a))
            .then(b.start.cmp(&a.start))
            .then_with(|| a.upid.0.cmp(&b.upid.0))
    });
    rows.truncate(limit);
    rows
}

/// The strip's line at `now` (Unix seconds): the newest running task with
/// its elapsed time, or [`IDLE_TEXT`].
pub fn strip_text(rows: &[TaskRow], now: i64) -> String {
    rows.iter()
        .filter(|r| r.state.running())
        .max_by_key(|r| r.start)
        .map(|r| {
            let label = r
                .server_label
                .as_ref()
                .map(|l| format!("{l}: "))
                .unwrap_or_default();
            format!(
                "{label}{} {} · {}",
                r.kind,
                r.target,
                elapsed(now - r.start)
            )
        })
        .unwrap_or_else(|| IDLE_TEXT.to_owned())
}

/// `5s`, then minutes only (`2m`, `1h 02m`), so a long task's text
/// changes once a minute.
pub fn elapsed(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        _ => format!("{}h {:02}m", secs / 3600, secs / 60 % 60),
    }
}

/// Splits all rows (merged with no limit) into the list's first `limit`
/// and every running row, which the strip is drawn from.
pub fn split_rows(mut rows: Vec<TaskRow>, limit: usize) -> (Vec<TaskRow>, Vec<TaskRow>) {
    let running = rows.iter().filter(|r| r.state.running()).cloned().collect();
    rows.truncate(limit);
    (rows, running)
}

/// The strip's progress indicator, a frame a second.
const SPINNER: [&str; 4] = ["◐", "◓", "◑", "◒"];

/// The spinner frame at `now`, only while a task Xorp started runs.
pub fn spinner(running: &[TaskRow], now: i64) -> Option<&'static str> {
    running
        .iter()
        .any(|r| r.ours)
        .then(|| SPINNER[now.rem_euclid(SPINNER.len() as i64) as usize])
}

/// Every time-dependent text the panel draws at `now`: the strip (and its
/// spinner) and, expanded, the listed running rows' elapsed times. The
/// clock redraws only when this changes.
pub fn drawn_text(running: &[TaskRow], list: &[TaskRow], expanded: bool, now: i64) -> String {
    let mut text = strip_text(running, now);
    if let Some(frame) = spinner(running, now) {
        text.push_str(frame);
    }
    if expanded {
        for r in list.iter().filter(|r| r.state.running()) {
            text.push('|');
            text.push_str(&elapsed(now - r.start));
        }
    }
    text
}

/// The notice for a tracked task's end; `title` is `{kind} {target}`.
pub fn finish_notice(title: &str, outcome: &TaskOutcome) -> String {
    match outcome {
        TaskOutcome::Ok => format!("{title} finished"),
        TaskOutcome::Warnings(_) => format!("{title} finished with warnings"),
        TaskOutcome::Failed(e) => format!("{title} failed: {e}"),
        TaskOutcome::Unknown => format!("{title}: {UNKNOWN_TEXT}"),
        TaskOutcome::Running => format!("{title} is running"),
    }
}

/// What the expanded list draws, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// The row at this index.
    Task(usize),
    /// A line of the open log under row `row`.
    Log { row: usize, text: String },
}

/// The rows, each failed row whose UPID is in `open` followed by its log
/// tail (or a line saying it is loading or empty).
pub fn display_lines(rows: &[TaskRow], open: &HashSet<String>) -> Vec<Line> {
    let mut lines = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        lines.push(Line::Task(i));
        if !matches!(row.state, TaskState::Failed(_)) || !open.contains(&row.upid.0) {
            continue;
        }
        let log = |text: &str| Line::Log {
            row: i,
            text: text.to_owned(),
        };
        if row.log_loading {
            lines.push(log("Loading log…"));
        } else if row.log_tail.is_empty() {
            lines.push(log("No log lines"));
        } else {
            lines.extend(row.log_tail.iter().map(|t| log(t)));
        }
    }
    lines
}

/// Now, in Unix seconds.
pub fn unix_now() -> i64 {
    unix(SystemTime::now())
}

fn unix(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn upid(node: &str, start: i64, kind: &str, id: &str) -> Upid {
        Upid(format!(
            "UPID:{node}:00001234:00005678:{start:08X}:{kind}:{id}:root@pam!xorp:"
        ))
    }

    fn summary(u: &Upid, end: Option<i64>, status: Option<&str>) -> TaskSummary {
        TaskSummary {
            upid: u.clone(),
            node: u.node().unwrap().to_owned(),
            kind: u.kind().unwrap().to_owned(),
            id: u.id().map(Into::into),
            user: "root@pam".into(),
            starttime: u.starttime().unwrap(),
            endtime: end,
            status: status.map(Into::into),
        }
    }

    fn tracked(u: &Upid, vmid: Option<u32>, outcome: TaskOutcome) -> TrackedTask {
        TrackedTask::for_test(
            "s1",
            u.node().unwrap(),
            u.clone(),
            vmid,
            UNIX_EPOCH + Duration::from_secs(u.starttime().unwrap() as u64),
            outcome,
        )
    }

    fn names(server: &str, vmid: u32) -> Option<String> {
        match (server, vmid) {
            ("s1", 102) => Some("db".into()),
            ("s2", 200) => Some("mail".into()),
            _ => None,
        }
    }

    fn one<'a>(
        tasks: &'a [TaskSummary],
        tracked: &'a [TrackedTask],
        logs: &'a HashMap<String, TaskLog>,
    ) -> ServerTasks<'a> {
        ServerTasks {
            id: "s1",
            label: "Lab",
            tasks,
            tracked,
            logs,
        }
    }

    /// The snapshot tasks read as titles: the guest's name, else its VMID;
    /// in the list's rows, a tracked row and the strip alike.
    #[test]
    fn snapshot_task_titles() {
        let title = |kind: &str, id: &str| {
            let (kind, target) = title_parts("s1", "pve1", kind, Some(id), &names);
            format!("{kind} {target}")
        };
        assert_eq!(title("qmsnapshot", "102"), "Snapshot db");
        assert_eq!(title("vzsnapshot", "104"), "Snapshot 104");
        assert_eq!(title("qmrollback", "102"), "Roll back db");
        assert_eq!(title("vzrollback", "104"), "Roll back 104");
        assert_eq!(title("qmdelsnapshot", "102"), "Delete snapshot of db");
        assert_eq!(title("vzdelsnapshot", "104"), "Delete snapshot of 104");
        // The others are unchanged.
        assert_eq!(title("qmstart", "102"), "start 102 db");
        assert_eq!(title("vzdump", "104"), "vzdump 104");
        assert_eq!(
            title_parts("s1", "pve1", "aptupdate", None, &names),
            ("aptupdate".to_owned(), "pve1".to_owned())
        );

        let listed = upid("pve1", 100, "qmdelsnapshot", "102");
        let ours = upid("pve1", 200, "vzrollback", "104");
        let tasks = vec![summary(&listed, Some(110), Some("OK"))];
        let tracked = vec![tracked(&ours, Some(104), TaskOutcome::Running)];
        let logs = HashMap::new();
        let rows = merge_tasks(&[one(&tasks, &tracked, &logs)], &names, LIMIT);
        let titles: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.kind.as_str(), r.target.as_str()))
            .collect();
        assert_eq!(
            titles,
            vec![("Roll back", "104"), ("Delete snapshot of", "db")]
        );
        assert_eq!(strip_text(&rows, 205), "Roll back 104 · 5s");
    }

    #[test]
    fn merge_orders_ours_running_first_then_newest() {
        let old_ours_running = upid("pve1", 100, "qmstart", "102");
        let newest_other = upid("pve1", 500, "vzdump", "");
        let mid_ours_done = upid("pve1", 300, "qmstop", "102");
        let other_running = upid("pve2", 400, "qmmigrate", "103");
        let oldest = upid("pve1", 50, "aptupdate", "");
        let tasks = vec![
            summary(&newest_other, Some(510), Some("OK")),
            summary(&oldest, Some(60), Some("OK")),
            summary(&other_running, None, None),
        ];
        let tracked = vec![
            tracked(&old_ours_running, Some(102), TaskOutcome::Running),
            tracked(&mid_ours_done, Some(102), TaskOutcome::Ok),
        ];
        let logs = HashMap::new();
        let rows = merge_tasks(&[one(&tasks, &tracked, &logs)], &names, LIMIT);
        let order: Vec<&Upid> = rows.iter().map(|r| &r.upid).collect();
        assert_eq!(
            order,
            vec![
                &old_ours_running,
                &newest_other,
                &other_running,
                &mid_ours_done,
                &oldest
            ]
        );
        let first = &rows[0];
        assert!(first.ours && first.state.running());
        assert_eq!(
            (first.kind.as_str(), first.target.as_str()),
            ("start", "102 db")
        );
        assert_eq!(first.user, "root@pam!xorp");
        assert_eq!((first.start, first.duration), (100, None));
        let backup = &rows[1];
        assert!(!backup.ours);
        assert_eq!(
            (backup.kind.as_str(), backup.target.as_str()),
            ("vzdump", "pve1")
        );
        assert_eq!(backup.duration, Some(10));
        assert_eq!(rows[2].target, "103", "no name known: the VMID");

        let rows = merge_tasks(&[one(&tasks, &tracked, &logs)], &names, 2);
        assert_eq!(rows.len(), 2, "limited");
        assert_eq!(rows[0].upid, old_ours_running);
    }

    #[test]
    fn merge_dedupes_by_upid_tracked_wins() {
        let a = upid("pve1", 100, "qmstop", "102");
        let b = upid("pve1", 200, "qmstart", "102");
        // The list still says running; the tracked status saw it fail.
        let tasks = vec![summary(&a, None, None), summary(&b, Some(230), Some("OK"))];
        let tracked = vec![
            tracked(&a, Some(102), TaskOutcome::Failed("unable to stop".into())),
            tracked(&b, Some(102), TaskOutcome::Unknown),
        ];
        let logs = HashMap::from([(
            a.0.clone(),
            TaskLog::Lines(vec!["TASK ERROR: unable to stop".into()]),
        )]);
        let rows = merge_tasks(&[one(&tasks, &tracked, &logs)], &names, LIMIT);
        assert_eq!(rows.len(), 2, "one row per UPID");
        let stop = rows.iter().find(|r| r.upid == a).unwrap();
        assert!(stop.ours);
        assert_eq!(stop.state, TaskState::Failed("unable to stop".into()));
        assert_eq!(stop.log_tail, vec!["TASK ERROR: unable to stop".to_owned()]);
        // Given up on, but the list saw it end: the list's end is shown.
        let start = rows.iter().find(|r| r.upid == b).unwrap();
        assert!(start.ours);
        assert_eq!(start.state, TaskState::Ok);
        assert_eq!(start.duration, Some(30));

        // Given up on and not in the list: unknown.
        let rows = merge_tasks(&[one(&[], &tracked[1..], &logs)], &names, LIMIT);
        assert_eq!(rows[0].state, TaskState::Unknown);
        assert_eq!(rows[0].state.label(), UNKNOWN_TEXT);
    }

    #[test]
    fn server_label_only_with_many_servers() {
        let a = upid("pve1", 100, "qmstart", "102");
        let b = upid("pve9", 200, "vzstart", "200");
        let ta = vec![summary(&a, Some(101), Some("OK"))];
        let tb = vec![summary(&b, Some(201), Some("OK"))];
        let logs = HashMap::new();
        let rows = merge_tasks(&[one(&ta, &[], &logs)], &names, LIMIT);
        assert_eq!(rows[0].server_label, None);

        let second = ServerTasks {
            id: "s2",
            label: "Home",
            tasks: &tb,
            tracked: &[],
            logs: &logs,
        };
        let rows = merge_tasks(&[one(&ta, &[], &logs), second], &names, LIMIT);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].server_label.as_deref(), Some("Home"));
        assert_eq!(rows[0].server, "s2");
        assert_eq!(rows[0].target, "200 mail", "names are per server");
        assert_eq!(rows[1].server_label.as_deref(), Some("Lab"));
        assert_eq!(rows[1].target, "102 db");
    }

    #[test]
    fn strip_text_idle_and_running() {
        assert_eq!(strip_text(&[], 1000), IDLE_TEXT);
        let done = upid("pve1", 900, "qmstop", "102");
        let older = upid("pve1", 100, "vzdump", "");
        let newer = upid("pve1", 880, "qmstart", "102");
        let tasks = vec![
            summary(&done, Some(950), Some("OK")),
            summary(&older, None, None),
            summary(&newer, None, None),
        ];
        let logs = HashMap::new();
        let rows = merge_tasks(&[one(&tasks[..1], &[], &logs)], &names, LIMIT);
        assert_eq!(strip_text(&rows, 1000), IDLE_TEXT, "nothing running");
        let rows = merge_tasks(&[one(&tasks, &[], &logs)], &names, LIMIT);
        assert_eq!(strip_text(&rows, 1003), "start 102 db · 2m");
        assert_eq!(elapsed(-3), "0s", "a clock behind the server's");
        assert_eq!(elapsed(5), "5s");
        assert_eq!(elapsed(59), "59s");
        assert_eq!(elapsed(123), "2m", "minutes only past the first one");
        assert_eq!(elapsed(3720), "1h 02m");
    }

    /// A long cluster task Xorp didn't start changes the drawn text once a
    /// minute, so the clock redraws once a minute; one of Xorp's spins
    /// every second.
    #[test]
    fn redraw_only_when_the_drawn_text_changes() {
        let backup = upid("pve1", 0, "vzdump", "");
        let tasks = vec![summary(&backup, None, None)];
        let logs = HashMap::new();
        let rows = merge_tasks(&[one(&tasks, &[], &logs)], &names, LIMIT);
        let (list, running) = split_rows(rows, LIMIT);
        let redraws = |list: &[TaskRow], running: &[TaskRow], expanded| {
            let mut last = drawn_text(running, list, expanded, 60);
            let mut n = 0;
            for now in 61..240 {
                let text = drawn_text(running, list, expanded, now);
                if text != last {
                    n += 1;
                    last = text;
                }
            }
            n
        };
        assert_eq!(redraws(&list, &running, false), 2, "at 2m and 3m");
        assert_eq!(redraws(&list, &running, true), 2, "the list's cells too");
        assert_eq!(spinner(&running, 61), None, "no spinner for others'");

        let start = upid("pve1", 0, "qmstart", "102");
        let tracked = vec![tracked(&start, Some(102), TaskOutcome::Running)];
        let rows = merge_tasks(&[one(&tasks, &tracked, &logs)], &names, LIMIT);
        let (list, running) = split_rows(rows, LIMIT);
        assert!(spinner(&running, 61).is_some());
        assert!(redraws(&list, &running, false) > 100, "Xorp's task spins");
    }

    /// The strip comes from every row, not just those listed.
    #[test]
    fn strip_sees_rows_past_the_limit() {
        let old = upid("pve1", 10, "vzdump", "");
        let mut tasks = vec![summary(&old, None, None)];
        for n in 0..3 {
            let u = upid("pve1", 100 + n, "aptupdate", "");
            tasks.push(summary(&u, Some(101 + n), Some("OK")));
        }
        let logs = HashMap::new();
        let rows = merge_tasks(&[one(&tasks, &[], &logs)], &names, usize::MAX);
        let (list, running) = split_rows(rows, 2);
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|r| r.upid != old));
        assert_eq!(strip_text(&running, 70), "vzdump pve1 · 1m");
    }

    #[test]
    fn failed_task_state_carries_exitstatus() {
        let u = upid("pve1", 100, "qmstop", "102");
        let failed = summary(&u, Some(101), Some("VM quit/powerdown failed"));
        assert_eq!(
            TaskState::of_summary(&failed),
            TaskState::Failed("VM quit/powerdown failed".into())
        );
        assert_eq!(
            TaskState::of_summary(&failed).label(),
            "failed: VM quit/powerdown failed"
        );
        assert_eq!(
            TaskState::of_summary(&summary(&u, None, None)),
            TaskState::Running
        );
        assert_eq!(
            TaskState::of_summary(&summary(&u, None, Some("running"))),
            TaskState::Running
        );
        assert_eq!(
            TaskState::of_summary(&summary(&u, Some(101), Some("OK"))),
            TaskState::Ok
        );
        assert_eq!(
            TaskState::of_summary(&summary(&u, Some(101), None)),
            TaskState::Unknown
        );
        assert_eq!(
            TaskState::of_outcome(&TaskOutcome::Failed("x".into())),
            TaskState::Failed("x".into())
        );
        assert_eq!(
            TaskState::of_outcome(&TaskOutcome::Unknown),
            TaskState::Unknown
        );
        // Warnings are a success, as in the Proxmox UI.
        let warned = TaskState::of_summary(&summary(&u, Some(101), Some("WARNINGS: 2")));
        assert_eq!(warned, TaskState::Warnings("WARNINGS: 2".into()));
        assert_eq!(warned.label(), "OK · WARNINGS: 2");
        assert_eq!(
            TaskState::of_outcome(&TaskOutcome::Warnings("WARNINGS: 2".into())),
            warned
        );
    }

    #[test]
    fn finish_notice_text() {
        assert_eq!(
            finish_notice("start 102 db", &TaskOutcome::Ok),
            "start 102 db finished"
        );
        assert_eq!(
            finish_notice("stop 102 db", &TaskOutcome::Failed("unable to stop".into())),
            "stop 102 db failed: unable to stop"
        );
        assert_eq!(
            finish_notice("stop 102 db", &TaskOutcome::Unknown),
            "stop 102 db: Status unknown"
        );
        assert_eq!(
            finish_notice("start 102 db", &TaskOutcome::Warnings("WARNINGS: 1".into())),
            "start 102 db finished with warnings"
        );
    }

    #[test]
    fn failed_rows_open_to_their_log() {
        let a = upid("pve1", 300, "qmstop", "102");
        let b = upid("pve1", 200, "qmstart", "102");
        let c = upid("pve1", 100, "qmstart", "103");
        let tasks = vec![
            summary(&a, Some(301), Some("boom")),
            summary(&b, Some(201), Some("OK")),
            summary(&c, Some(101), Some("bang")),
        ];
        let logs = HashMap::from([
            (a.0.clone(), TaskLog::Lines(vec!["l1".into(), "l2".into()])),
            (c.0.clone(), TaskLog::Loading),
        ]);
        let rows = merge_tasks(&[one(&tasks, &[], &logs)], &names, LIMIT);
        assert!(rows[2].log_loading);
        assert!(
            !rows[0].needs_log() && !rows[2].needs_log(),
            "loaded, loading"
        );
        let open: HashSet<String> = [&a, &b, &c].iter().map(|u| u.0.clone()).collect();
        let lines = display_lines(&rows, &open);
        let log = |row, text: &str| Line::Log {
            row,
            text: text.into(),
        };
        assert_eq!(
            lines,
            vec![
                Line::Task(0),
                log(0, "l1"),
                log(0, "l2"),
                // Not failed: nothing to open.
                Line::Task(1),
                Line::Task(2),
                log(2, "Loading log…"),
            ]
        );
        assert_eq!(
            display_lines(&rows, &HashSet::new()),
            vec![Line::Task(0), Line::Task(1), Line::Task(2)]
        );

        // A failed fetch shows why, and opening the row again retries.
        let logs = HashMap::from([(c.0.clone(), TaskLog::Failed("timed out".into()))]);
        let rows = merge_tasks(&[one(&tasks, &[], &logs)], &names, LIMIT);
        assert!(rows[2].log_failed);
        assert_eq!(
            rows[2].log_tail,
            vec!["Couldn't load the log: timed out".to_owned()]
        );
        assert!(rows[2].needs_log());
        assert!(rows[0].needs_log(), "failed, never fetched");
        assert!(!rows[1].needs_log(), "not failed");
    }
}
