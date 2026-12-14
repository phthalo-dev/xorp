//! The configured Proxmox servers and their pollers.
//!
//! [`Servers`] holds one [`ServerState`] per server in settings. Each server
//! has one [`ApiClient`], built off the UI thread from its config and the
//! Keychain secret, and one poll loop: a GPUI task that ticks every second,
//! asks the server's [`PollClock`] what is due and runs each due request on
//! tokio. Results come back through the entity's weak handle; removing the
//! server (or dropping the entity) drops its loop and in-flight requests,
//! which aborts them.
//!
//! Trust is only ever recorded from [`ApiClient::probe`], which has its own
//! handshake record: the `Status` job probes first (on connect, then every
//! minute, catching certificate renewals), and the other kinds don't run
//! until a probe has succeeded.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant, SystemTime};

use gpui::{AppContext, Context, EventEmitter, Task};
use proxmox_api::tls::{CertProblem, CertTrust, Fingerprint, ObservedTrust};
use proxmox_api::{
    ApiClient, ApiError, ClusterNode, ClusterStatus, ConfigApplied, ConfigEdit, Endpoint,
    GuestKind, PowerAction, Quorum, Resource, Secret, SecretError, SecretStore, TaskStatus,
    TaskSummary, Upid, Version,
};

use crate::poll::{PollClock, PollKind};
use crate::runtime;
use crate::settings::{GuestSettings, ServerConfig, Settings};
use crate::tasks;

/// How often each server's poll loop asks its clock what is due. Also how
/// often a tracked task's status is asked for.
const TICK: Duration = Duration::from_secs(1);
/// How long a guest stays pending if its task never reports an end (lost
/// task, unreachable server), so it is never locked for good.
pub const PENDING_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a snapshot, rollback, snapshot-delete or QEMU config task is
/// followed, and keeps its guest busy, before it is given up on: a RAM
/// snapshot of a large VM takes minutes.
pub const LONG_TASK_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The task types followed for [`LONG_TASK_TIMEOUT`].
const LONG_TASKS: [&str; 7] = [
    "qmsnapshot",
    "vzsnapshot",
    "qmrollback",
    "vzrollback",
    "qmdelsnapshot",
    "vzdelsnapshot",
    "qmconfig",
];

/// How long task `upid` is followed (and its guest kept busy) before it is
/// given up on, by its type: [`LONG_TASK_TIMEOUT`] for the snapshot and
/// config tasks, [`PENDING_TIMEOUT`] for the rest (power actions).
pub fn follow_window(upid: &Upid) -> Duration {
    match upid.kind() {
        Some(kind) if LONG_TASKS.contains(&kind) => LONG_TASK_TIMEOUT,
        _ => PENDING_TIMEOUT,
    }
}
/// How many finished tracked tasks a server keeps for the tasks panel.
pub const FINISHED_KEPT: usize = 20;
/// A tracked task is given up on (outcome unknown) after this many failed
/// status requests in a row, or after its [`follow_window`].
pub const MAX_TASK_ERRORS: u32 = 5;
/// How many of a failed task's last log lines are kept.
pub const LOG_TAIL: usize = 10;
/// How many log lines are asked for: the tail is cut from them. A power
/// action's log is a handful of lines.
const LOG_FETCH_LIMIT: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServersEvent {
    /// Something shown for this server changed (data, error, staleness,
    /// connecting), or it was added, edited or removed.
    Changed(String),
    /// The server's certificate was refused; it stops polling until it is
    /// trusted ([`Servers::trust_presented`]) or edited.
    CertProblem(String, CertProblem),
    /// The server was removed, or edited to another endpoint: its actions
    /// in flight are forgotten and none of its tasks will report again.
    Reset(String),
    /// A power or snapshot action for guest `vmid` on server `server`
    /// became task `upid`, which is now tracked.
    ActionStarted {
        server: String,
        vmid: u32,
        upid: Upid,
    },
    /// A power or snapshot action for guest `vmid` on server `server`
    /// failed before it became a task; `message` is the error's UI text.
    ActionFailed {
        server: String,
        vmid: u32,
        message: String,
    },
    /// A tracked task ended, or Xorp gave up following it
    /// ([`TaskOutcome::Unknown`]).
    TaskFinished {
        server: String,
        upid: Upid,
        outcome: TaskOutcome,
    },
}

/// How a tracked task turned out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome {
    Running,
    /// Exit status `OK`.
    Ok,
    /// Succeeded with warnings: an exit status starting `WARNINGS` (as the
    /// Proxmox UI reads it), kept as it was.
    Warnings(String),
    /// Any other exit status.
    Failed(String),
    /// How it ended is not known: Xorp gave up following it (no end within
    /// its [`follow_window`], or [`MAX_TASK_ERRORS`] failed status requests
    /// in a row), or it ended with no exit status.
    Unknown,
}

impl TaskOutcome {
    /// The outcome a status shows.
    fn of(status: &TaskStatus) -> TaskOutcome {
        match (status.running, status.exitstatus.as_deref()) {
            (true, _) => TaskOutcome::Running,
            (false, Some("OK")) => TaskOutcome::Ok,
            (false, Some(w)) if w.starts_with("WARNINGS") => TaskOutcome::Warnings(w.to_owned()),
            (false, Some(other)) => TaskOutcome::Failed(other.to_owned()),
            (false, None) => TaskOutcome::Unknown,
        }
    }
}

/// A task Xorp started and follows (`/nodes/{node}/tasks/{upid}/status`,
/// every second until it ends or is given up on). Not persisted.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedTask {
    pub server: String,
    pub node: String,
    pub upid: Upid,
    /// The guest it was started for.
    pub vmid: Option<u32>,
    pub started: SystemTime,
    /// The last status seen.
    pub status: TaskStatus,
    pub outcome: TaskOutcome,
    /// When it ended (or was given up on), by this Mac's clock.
    pub finished: Option<SystemTime>,
    /// The last [`LOG_TAIL`] log lines, fetched once it failed.
    pub log_tail: Vec<String>,
    /// Failed status requests in a row.
    errors: u32,
    /// When it was tracked.
    tracked_at: Instant,
    /// When it is given up on.
    follow_until: Instant,
}

/// A task's log, as fetched for the tasks panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskLog {
    /// Asked for (or waiting for the server to be reachable).
    Loading,
    /// The last [`LOG_TAIL`] lines.
    Lines(Vec<String>),
    /// The request failed: the error's text.
    Failed(String),
}

impl TrackedTask {
    pub fn running(&self) -> bool {
        self.outcome == TaskOutcome::Running
    }

    /// It succeeded, perhaps with warnings.
    pub fn ok(&self) -> bool {
        matches!(self.outcome, TaskOutcome::Ok | TaskOutcome::Warnings(_))
    }

    /// Tests: a task with this outcome, tracked now.
    #[cfg(test)]
    pub(crate) fn for_test(
        server: &str,
        node: &str,
        upid: Upid,
        vmid: Option<u32>,
        started: SystemTime,
        outcome: TaskOutcome,
    ) -> TrackedTask {
        let now = Instant::now();
        let follow_until = now + follow_window(&upid);
        TrackedTask {
            server: server.to_owned(),
            node: node.to_owned(),
            upid,
            vmid,
            started,
            status: TaskStatus {
                running: outcome == TaskOutcome::Running,
                exitstatus: None,
            },
            finished: (outcome != TaskOutcome::Running).then_some(started),
            outcome,
            log_tail: Vec::new(),
            errors: 0,
            tracked_at: now,
            follow_until,
        }
    }
}

/// A tracked task's end, from [`ServerState::apply_task_status`] or
/// [`ServerState::expire_tracked`].
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEnd {
    pub upid: Upid,
    pub vmid: Option<u32>,
    pub outcome: TaskOutcome,
}

/// One pending guest's mark.
#[derive(Debug, Clone, PartialEq)]
struct PendingMark {
    /// The power call that set it: an answer to another call leaves it be.
    id: u64,
    /// It clears now at the latest.
    until: Instant,
    /// The task that owns it, once the call answered with its UPID. Only
    /// that task's end settles it.
    owner: Option<Upid>,
    /// The owner ended at this instant: the mark clears once a resources
    /// answer requested after then is in, so the row never shows the
    /// state from before the action.
    settling_since: Option<Instant>,
}

/// Whom a power call's answer is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerCall {
    /// The server's endpoint generation when the call was sent.
    pub endpoint_gen: u64,
    /// The pending mark it set.
    pub mark: u64,
    pub node: String,
    pub vmid: u32,
}

/// A snapshot call on a guest ([`Servers::snapshot_action`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotAction {
    /// `vmstate`: include RAM (sent only for a VM).
    Create {
        name: String,
        description: String,
        vmstate: bool,
    },
    Rollback {
        name: String,
    },
    Delete {
        name: String,
    },
}

/// Why a server is not up to date.
#[derive(Debug)]
pub enum ServerError {
    /// A request failed.
    Api(ApiError),
    /// No secret is stored for the server.
    NoSecret { label: String },
    /// Reading the secret store failed.
    Secret { label: String, error: SecretError },
    /// Writing the secret store failed.
    SaveSecret { label: String, error: SecretError },
}

impl ServerError {
    /// The text shown to the user.
    pub fn message(&self) -> String {
        match self {
            ServerError::Api(e) => e.message(),
            ServerError::NoSecret { label } => {
                format!("No API token in Keychain for {label}. Edit the server to add it.")
            }
            ServerError::Secret { label, error } => {
                format!("Couldn't read the API token for {label} from Keychain: {error}")
            }
            ServerError::SaveSecret { label, error } => {
                format!("Couldn't save the API token for {label} to Keychain: {error}")
            }
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// One data request's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum PollData {
    Resources(Vec<Resource>),
    Status(ClusterStatus),
    Tasks(Vec<TaskSummary>),
}

/// One finished poll job.
#[derive(Debug)]
pub enum Job {
    /// `Resources` or `Tasks`: a plain request. Never carries trust.
    Poll(Result<PollData, ApiError>),
    /// `Status`: the probe, and only if it succeeded, its handshake record
    /// and `/cluster/status`'s result.
    Status(Result<(ObservedTrust, Result<ClusterStatus, ApiError>), ApiError>),
}

/// What applying a job asks of the caller.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Something shown changed: emit `Changed`.
    pub changed: bool,
    /// A successful probe found a new system-trusted certificate, already
    /// recorded in `config`: save settings and rebuild the client.
    pub record_trust: Option<Fingerprint>,
    /// The certificate was just refused: emit `CertProblem`. Polling stops.
    pub cert_problem: Option<CertProblem>,
}

/// One configured server: its config, client, last data and health.
pub struct ServerState {
    pub config: ServerConfig,
    /// `None` while connecting, or when it can't be built (no secret, bad
    /// host).
    pub client: Option<ApiClient>,
    pub resources: Vec<Resource>,
    pub nodes: Vec<ClusterNode>,
    /// From `/cluster/status`; `None` when standalone or not yet answered.
    pub quorum: Option<Quorum>,
    pub tasks: Vec<TaskSummary>,
    /// When a poll last succeeded. Not a `Changed` trigger on its own.
    pub last_ok: Option<SystemTime>,
    /// Some poll kind is failing, so the data shown may be out of date.
    pub stale: bool,
    pub cert_problem: Option<CertProblem>,
    /// VMIDs with a power action in flight: from the call until its task
    /// ended and resources were read after that, the call fails, or
    /// [`PENDING_TIMEOUT`] (its task's [`follow_window`] once it has one).
    pub pending: HashSet<u32>,
    /// Each pending VMID's mark (the keys are `pending`).
    pending_marks: HashMap<u32, PendingMark>,
    /// The last mark id handed out. Never reset, so ids stay unique.
    next_mark: u64,
    /// Bumped when an edit points the server elsewhere: power answers sent
    /// before are dropped.
    endpoint_gen: u64,
    /// When the resources request in flight was sent.
    resources_started: Option<Instant>,
    /// Counts successful resources answers (changed or not). Never reset,
    /// so a reader can tell a list fetched after some moment from one
    /// fetched before.
    resources_seq: u64,
    /// Successful answers per poll kind (changed or not). Never reset.
    answered: HashMap<PollKind, u64>,
    /// `answered` when the last (re)connect or endpoint change began: see
    /// [`answered_since_connect`](Self::answered_since_connect).
    answered_at_connect: HashMap<PollKind, u64>,
    /// Tasks Xorp started here, oldest first.
    pub tracked: Vec<TrackedTask>,
    /// Fetched (or loading) logs, by UPID: failed tracked tasks', and those
    /// the panel asked for. Only for tasks still listed or tracked.
    pub logs: HashMap<String, TaskLog>,
    /// Logs wanted but not yet asked for (no client yet), as node and UPID.
    log_queue: Vec<(String, Upid)>,
    /// Log requests in flight, by UPID, with their node.
    log_requests: HashMap<String, (String, Task<()>)>,
    /// The client is being built (Keychain read) off the UI thread.
    pub connecting: bool,
    /// Why the client couldn't be built.
    setup_error: Option<ServerError>,
    /// The last error of each kind that is currently failing.
    kind_errors: HashMap<PollKind, ServerError>,
    /// Bumped by every (re)connect; results from an older one are dropped.
    connect_gen: u64,
    clock: PollClock,
    /// The request in flight (or last run) per kind. Dropping one aborts it.
    requests: HashMap<PollKind, Task<()>>,
    /// Each tracked task's status request in flight, by UPID.
    task_requests: HashMap<String, Task<()>>,
    /// Power calls in flight, by mark id. Kept through a reconnect or an
    /// endpoint change: dropping one would abort a POST that may already
    /// have acted.
    power_requests: HashMap<u64, Task<()>>,
    connect_task: Option<Task<()>>,
    _poll: Option<Task<()>>,
}

impl ServerState {
    fn new(config: ServerConfig, now: Instant) -> ServerState {
        ServerState {
            config,
            client: None,
            resources: Vec::new(),
            nodes: Vec::new(),
            quorum: None,
            tasks: Vec::new(),
            last_ok: None,
            stale: false,
            cert_problem: None,
            pending: HashSet::new(),
            pending_marks: HashMap::new(),
            next_mark: 0,
            endpoint_gen: 0,
            resources_started: None,
            resources_seq: 0,
            answered: HashMap::new(),
            answered_at_connect: HashMap::new(),
            tracked: Vec::new(),
            logs: HashMap::new(),
            log_queue: Vec::new(),
            log_requests: HashMap::new(),
            connecting: false,
            setup_error: None,
            kind_errors: HashMap::new(),
            connect_gen: 0,
            clock: PollClock::before_probe(now),
            requests: HashMap::new(),
            task_requests: HashMap::new(),
            power_requests: HashMap::new(),
            connect_task: None,
            _poll: None,
        }
    }

    /// What is shown as the server's error: a setup failure, else a refused
    /// certificate, else the first failing kind's error.
    pub fn error(&self) -> Option<&ServerError> {
        self.setup_error.as_ref().or_else(|| {
            let failing = || {
                PollKind::ALL
                    .into_iter()
                    .filter_map(|k| self.kind_errors.get(&k))
            };
            failing()
                .find(|e| matches!(e, ServerError::Api(ApiError::Cert { .. })))
                .or_else(|| failing().next())
        })
    }

    fn error_message(&self) -> Option<String> {
        self.error().map(ServerError::message)
    }

    /// Not polling: connecting, no client, or a refused certificate.
    pub fn halted(&self) -> bool {
        self.connecting || self.client.is_none() || self.cert_problem.is_some()
    }

    /// Bumped when an edit points the server elsewhere (see
    /// [`Servers::client_for`]).
    pub fn endpoint_gen(&self) -> u64 {
        self.endpoint_gen
    }

    /// How many resources answers have been taken so far: a larger value
    /// means `resources` was fetched since.
    pub fn resources_seq(&self) -> u64 {
        self.resources_seq
    }

    /// How many successful answers of `kind` have been taken so far. Never
    /// reset, like [`resources_seq`](Self::resources_seq).
    pub fn answered(&self, kind: PollKind) -> u64 {
        self.answered.get(&kind).copied().unwrap_or(0)
    }

    /// Whether `kind` has answered at least once since the last (re)connect
    /// or endpoint change began.
    pub fn answered_since_connect(&self, kind: PollKind) -> bool {
        self.answered(kind) > self.answered_at_connect.get(&kind).copied().unwrap_or(0)
    }

    /// From now on, [`answered_since_connect`](Self::answered_since_connect)
    /// waits for a fresh answer of each kind.
    fn mark_answered_baseline(&mut self) {
        self.answered_at_connect = self.answered.clone();
    }

    /// Starts a (re)connect: drops the client and in-flight requests, shuts
    /// the clock until the next successful probe and clears errors. Returns
    /// the generation the connect's result must carry.
    fn begin_connect(&mut self, now: Instant) -> u64 {
        self.connect_gen += 1;
        self.connecting = true;
        self.mark_answered_baseline();
        self.requests.clear();
        self.task_requests.clear();
        self.resources_started = None;
        // Dropping a log request aborts it: ask again once reconnected.
        for (upid, (node, _)) in self.log_requests.drain() {
            self.log_queue.push((node, Upid(upid)));
        }
        self.connect_task = None;
        self.clock = PollClock::before_probe(now);
        self.client = None;
        self.cert_problem = None;
        self.setup_error = None;
        self.kind_errors.clear();
        self.stale = false;
        self.connect_gen
    }

    /// Takes a connect's result, unless a newer connect has begun. Whether
    /// it was taken.
    fn finish_connect(&mut self, connect_gen: u64, result: Result<ApiClient, ServerError>) -> bool {
        if connect_gen != self.connect_gen {
            return false;
        }
        self.connecting = false;
        self.connect_task = None;
        match result {
            Ok(client) => self.client = Some(client),
            Err(e) => self.setup_error = Some(e),
        }
        true
    }

    /// Marks `vmid` pending until `now + PENDING_TIMEOUT` at the latest
    /// (until its task's [`follow_window`] once the call answers with one).
    /// The new mark's id, or `None` (nothing changes) if it already was.
    pub fn mark_pending(&mut self, vmid: u32, now: Instant) -> Option<u64> {
        if !self.pending.insert(vmid) {
            return None;
        }
        self.next_mark += 1;
        self.pending_marks.insert(
            vmid,
            PendingMark {
                id: self.next_mark,
                until: now + PENDING_TIMEOUT,
                owner: None,
                settling_since: None,
            },
        );
        Some(self.next_mark)
    }

    /// Whether `vmid` was pending.
    pub fn clear_pending(&mut self, vmid: u32) -> bool {
        self.pending_marks.remove(&vmid);
        self.pending.remove(&vmid)
    }

    /// Clears every VMID pending past its timeout; whether any was.
    pub fn expire_pending(&mut self, now: Instant) -> bool {
        let expired: Vec<u32> = self
            .pending_marks
            .iter()
            .filter(|(_, m)| now >= m.until)
            .map(|(&vmid, _)| vmid)
            .collect();
        for vmid in &expired {
            self.clear_pending(*vmid);
        }
        !expired.is_empty()
    }

    /// Forgets everything about the old endpoint's actions: pending marks,
    /// tracked tasks and their status requests. Power calls in flight are
    /// left to finish; their answers are dropped ([`Self::apply_power`]).
    fn reset_for_endpoint(&mut self) {
        self.endpoint_gen += 1;
        self.mark_answered_baseline();
        self.pending.clear();
        self.pending_marks.clear();
        self.tracked.clear();
        self.task_requests.clear();
        self.logs.clear();
        self.log_queue.clear();
        self.log_requests.clear();
    }

    /// `kind`'s request is being sent at `now`.
    fn start_kind(&mut self, kind: PollKind, now: Instant) {
        self.clock.started(kind, now);
        if kind == PollKind::Resources {
            self.resources_started = Some(now);
        }
    }

    /// Follows `upid` (once; a repeat is ignored) until it ends, or until
    /// `now +` its [`follow_window`].
    pub fn track(
        &mut self,
        node: &str,
        upid: Upid,
        vmid: Option<u32>,
        wall: SystemTime,
        now: Instant,
    ) {
        if self.tracked.iter().any(|t| t.upid == upid) {
            return;
        }
        let follow_until = now + follow_window(&upid);
        self.tracked.push(TrackedTask {
            server: self.config.id.clone(),
            node: node.to_owned(),
            upid,
            vmid,
            started: wall,
            status: TaskStatus {
                running: true,
                exitstatus: None,
            },
            outcome: TaskOutcome::Running,
            finished: None,
            log_tail: Vec::new(),
            errors: 0,
            tracked_at: now,
            follow_until,
        });
    }

    /// Wants task `upid`'s log tail: queued for the next tick, unless it is
    /// loading or loaded already (a failed fetch is tried again). Whether
    /// it was queued.
    pub fn want_log(&mut self, node: &str, upid: &Upid) -> bool {
        if matches!(
            self.logs.get(&upid.0),
            Some(TaskLog::Loading | TaskLog::Lines(_))
        ) {
            return false;
        }
        self.logs.insert(upid.0.clone(), TaskLog::Loading);
        self.log_queue.push((node.to_owned(), upid.clone()));
        true
    }

    /// The logs to ask for now; they are then in flight.
    fn take_log_queue(&mut self) -> Vec<(String, Upid)> {
        std::mem::take(&mut self.log_queue)
    }

    /// Takes a log request's answer: keeps the last [`LOG_TAIL`] lines (on
    /// the tracked task too) or the error's text. Whether it was taken: an
    /// answer for a log no longer wanted (the endpoint changed) is dropped.
    pub fn apply_log(&mut self, upid: &Upid, result: Result<Vec<String>, ApiError>) -> bool {
        self.log_requests.remove(&upid.0);
        let Some(log) = self.logs.get_mut(&upid.0) else {
            return false;
        };
        if *log != TaskLog::Loading {
            return false;
        }
        *log = match result {
            Ok(mut lines) => {
                let tail = lines.split_off(lines.len().saturating_sub(LOG_TAIL));
                if let Some(t) = self.tracked.iter_mut().find(|t| t.upid == *upid) {
                    t.log_tail = tail.clone();
                }
                TaskLog::Lines(tail)
            }
            Err(e) => TaskLog::Failed(e.message()),
        };
        true
    }

    /// Forgets the logs of tasks neither listed nor tracked any more, with
    /// their queued or in-flight requests (dropping one aborts it).
    fn prune_logs(&mut self) {
        let tasks = &self.tasks;
        let tracked = &self.tracked;
        let kept = |upid: &str| {
            tasks.iter().any(|t| t.upid.0 == upid) || tracked.iter().any(|t| t.upid.0 == upid)
        };
        self.logs.retain(|upid, _| kept(upid));
        self.log_queue.retain(|(_, upid)| kept(&upid.0));
        self.log_requests.retain(|upid, _| kept(upid));
    }

    /// The running tracked tasks with no status request in flight.
    fn tasks_to_poll(&self) -> Vec<(String, Upid)> {
        self.tracked
            .iter()
            .filter(|t| t.running() && !self.task_requests.contains_key(&t.upid.0))
            .map(|t| (t.node.clone(), t.upid.clone()))
            .collect()
    }

    /// Takes a tracked task's status answer at `now`. A failed request is
    /// asked again next second, up to [`MAX_TASK_ERRORS`] in a row, then
    /// the task ends as [`TaskOutcome::Unknown`]. The end, if it ended.
    pub fn apply_task_status(
        &mut self,
        upid: &Upid,
        result: Result<TaskStatus, ApiError>,
        now: Instant,
    ) -> Option<TaskEnd> {
        let task = self
            .tracked
            .iter_mut()
            .find(|t| t.upid == *upid && t.running())?;
        match result {
            Err(_) => {
                task.errors += 1;
                if task.errors < MAX_TASK_ERRORS {
                    return None;
                }
                task.outcome = TaskOutcome::Unknown;
            }
            Ok(status) => {
                task.errors = 0;
                task.outcome = TaskOutcome::of(&status);
                task.status = status;
                if task.running() {
                    return None;
                }
            }
        }
        Some(self.ended(upid, now))
    }

    /// Gives up on running tasks past their follow time: they end as
    /// [`TaskOutcome::Unknown`].
    pub fn expire_tracked(&mut self, now: Instant) -> Vec<TaskEnd> {
        let overdue: Vec<Upid> = self
            .tracked
            .iter()
            .filter(|t| t.running() && now >= t.follow_until)
            .map(|t| t.upid.clone())
            .collect();
        overdue
            .into_iter()
            .map(|upid| {
                if let Some(t) = self.tracked.iter_mut().find(|t| t.upid == upid) {
                    t.outcome = TaskOutcome::Unknown;
                }
                self.task_requests.remove(&upid.0);
                self.ended(&upid, now)
            })
            .collect()
    }

    /// Bookkeeping for task `upid`, which just ended at `now`: its guest's
    /// mark, if this task owns it, starts settling (and resources are due
    /// at once); finished tasks beyond [`FINISHED_KEPT`] go.
    fn ended(&mut self, upid: &Upid, now: Instant) -> TaskEnd {
        let task = self
            .tracked
            .iter_mut()
            .find(|t| t.upid == *upid)
            .expect("an ended task is tracked");
        task.finished = Some(task.started + now.saturating_duration_since(task.tracked_at));
        let end = TaskEnd {
            upid: upid.clone(),
            vmid: task.vmid,
            outcome: task.outcome.clone(),
        };
        if matches!(end.outcome, TaskOutcome::Failed(_)) {
            let node = task.node.clone();
            self.want_log(&node, upid);
        }
        if let Some(mark) = end
            .vmid
            .and_then(|vmid| self.pending_marks.get_mut(&vmid))
            .filter(|m| m.owner.as_ref() == Some(upid))
        {
            mark.settling_since = Some(now);
            self.clock.poll_now(PollKind::Resources, now);
        }
        let finished = self.tracked.iter().filter(|t| !t.running()).count();
        let mut drop = finished.saturating_sub(FINISHED_KEPT);
        self.tracked.retain(|t| {
            if drop > 0 && !t.running() {
                drop -= 1;
                false
            } else {
                true
            }
        });
        self.prune_logs();
        end
    }

    /// A resources answer requested at `started` is in: clears the marks
    /// whose task ended by then. An end at the very instant counts, so a
    /// coarse clock never costs an extra round trip. If some still settle, resources are
    /// due again at once. Whether any cleared.
    fn settle(&mut self, started: Instant, now: Instant) -> bool {
        let settled: Vec<u32> = self
            .pending_marks
            .iter()
            .filter(|(_, m)| m.settling_since.is_some_and(|end| started >= end))
            .map(|(&vmid, _)| vmid)
            .collect();
        for vmid in &settled {
            self.clear_pending(*vmid);
        }
        if self
            .pending_marks
            .values()
            .any(|m| m.settling_since.is_some())
        {
            self.clock.poll_now(PollKind::Resources, now);
        }
        !settled.is_empty()
    }

    /// Takes a power call's answer. `None` if it is for an endpoint the
    /// server no longer has. A UPID is tracked and owns the call's mark (if
    /// that mark still stands); an error clears the call's mark and gives
    /// the text to show.
    pub fn apply_power(
        &mut self,
        call: &PowerCall,
        result: Result<Upid, ApiError>,
        wall: SystemTime,
        now: Instant,
    ) -> Option<Result<Upid, String>> {
        if call.endpoint_gen != self.endpoint_gen {
            return None;
        }
        let ours = self
            .pending_marks
            .get(&call.vmid)
            .is_some_and(|m| m.id == call.mark);
        Some(match result {
            Ok(upid) => {
                self.track(&call.node, upid.clone(), Some(call.vmid), wall, now);
                if ours && let Some(mark) = self.pending_marks.get_mut(&call.vmid) {
                    // Busy for as long as its task is followed.
                    mark.until = mark.until.max(now + follow_window(&upid));
                    mark.owner = Some(upid.clone());
                }
                Ok(upid)
            }
            Err(e) => {
                if ours {
                    self.clear_pending(call.vmid);
                }
                Err(e.message())
            }
        })
    }

    /// Takes a config save's answer (see [`Servers::save_config`]): a
    /// task (QEMU) is tracked and owns the call's mark like a power
    /// action's; an at-once answer (LXC) or an error clears the mark.
    /// `false` (nothing changes) if it is for an endpoint the server no
    /// longer has.
    pub fn apply_config(
        &mut self,
        call: &PowerCall,
        result: &Result<ConfigApplied, ApiError>,
        wall: SystemTime,
        now: Instant,
    ) -> bool {
        if call.endpoint_gen != self.endpoint_gen {
            return false;
        }
        if let Ok(ConfigApplied::Task(upid)) = result {
            self.apply_power(call, Ok(upid.clone()), wall, now);
        } else if self
            .pending_marks
            .get(&call.vmid)
            .is_some_and(|m| m.id == call.mark)
        {
            self.clear_pending(call.vmid);
        }
        true
    }

    /// Stores one finished job.
    pub fn apply_job(
        &mut self,
        kind: PollKind,
        job: Job,
        wall: SystemTime,
        now: Instant,
    ) -> Outcome {
        let (probed, result) = match job {
            Job::Poll(result) => (None, result),
            Job::Status(Err(e)) => (None, Err(e)),
            Job::Status(Ok((observed, status))) => (Some(observed), status.map(PollData::Status)),
        };
        self.clock.finished(kind, result.is_ok(), now);
        let resources_started = if kind == PollKind::Resources {
            self.resources_started.take()
        } else {
            None
        };
        let mut outcome = Outcome::default();
        if self.cert_problem.is_some() {
            // Halted on a refused certificate: a late answer changes nothing
            // until the user trusts it or edits the server.
            return outcome;
        }
        if let Some(observed) = &probed {
            self.clock.opened();
            if let Some(fp) = trust_to_record(&self.config, observed) {
                self.config.record_trust(fp, true);
                outcome.record_trust = Some(fp);
            }
        }

        let before = (self.error_message(), self.stale);
        match result {
            Ok(data) => {
                *self.answered.entry(kind).or_insert(0) += 1;
                outcome.changed = match data {
                    PollData::Resources(v) => {
                        self.resources_seq += 1;
                        replace(&mut self.resources, v)
                    }
                    PollData::Status(v) => {
                        let nodes = replace(&mut self.nodes, v.nodes);
                        let quorum = replace(&mut self.quorum, v.quorum);
                        nodes | quorum
                    }
                    PollData::Tasks(v) => {
                        let changed = replace(&mut self.tasks, v);
                        self.prune_logs();
                        changed
                    }
                };
                self.kind_errors.remove(&kind);
                self.last_ok = Some(wall);
                if let Some(started) = resources_started {
                    outcome.changed |= self.settle(started, now);
                }
            }
            Err(e) => {
                if let ApiError::Cert { problem, .. } = &e {
                    self.cert_problem = Some(problem.clone());
                    outcome.cert_problem = Some(problem.clone());
                }
                self.kind_errors.insert(kind, ServerError::Api(e));
            }
        }
        self.stale = !self.kind_errors.is_empty();
        outcome.changed |= before != (self.error_message(), self.stale);
        outcome
    }
}

/// Sets `slot` to `new`; whether it differed.
fn replace<T: PartialEq>(slot: &mut T, new: T) -> bool {
    if *slot == new {
        false
    } else {
        *slot = new;
        true
    }
}

/// The fingerprint to record as system-trusted after a successful probe:
/// the system accepted the certificate and it is new to us (first contact,
/// or a renewal).
fn trust_to_record(config: &ServerConfig, observed: &ObservedTrust) -> Option<Fingerprint> {
    if !observed.accepted_by_system {
        return None;
    }
    let presented = observed.presented?;
    match config.trust() {
        CertTrust::Unknown => Some(presented),
        CertTrust::System { last } | CertTrust::Pinned(last) => {
            (last != presented).then_some(presented)
        }
    }
}

/// Builds a server's client: stores `new_secret` first if given, then reads
/// the secret back. Blocking (Keychain): run off the UI thread.
fn build_client(
    config: &ServerConfig,
    secrets: &dyn SecretStore,
    new_secret: Option<Secret>,
) -> Result<ApiClient, ServerError> {
    let label = || config.label.clone();
    if let Some(secret) = new_secret {
        secrets
            .set(&config.id, &secret)
            .map_err(|error| ServerError::SaveSecret {
                label: label(),
                error,
            })?;
    }
    let secret = match secrets.get(&config.id) {
        Ok(Some(secret)) => secret,
        Ok(None) => return Err(ServerError::NoSecret { label: label() }),
        Err(error) => {
            return Err(ServerError::Secret {
                label: label(),
                error,
            });
        }
    };
    ApiClient::new(config.endpoint(), secret, config.trust())
        .map(|(client, _observer)| client)
        .map_err(ServerError::Api)
}

pub use crate::tree_shell::ssh_address;

/// The registry of configured servers. Created once at app start.
pub struct Servers {
    servers: Vec<ServerState>,
    settings_path: Option<PathBuf>,
    secrets: Arc<dyn SecretStore>,
    /// The last Keychain job per account (the server id): each new one
    /// waits for it, so a removal's delete never overtakes an earlier
    /// write. Kept here, not in the server's state, so removing the server
    /// never drops (cancels) them.
    keychain: HashMap<String, Task<()>>,
}

impl EventEmitter<ServersEvent> for Servers {}

impl Servers {
    /// Loads the servers from settings and starts each one's connect (off
    /// the UI thread) and poll loop.
    pub fn new(
        settings_path: Option<PathBuf>,
        secrets: Arc<dyn SecretStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        let configs = settings_path
            .as_deref()
            .map(|p| Settings::load_or_default(p).servers)
            .unwrap_or_default();
        let mut servers = Servers {
            servers: Vec::new(),
            settings_path,
            secrets,
            keychain: HashMap::new(),
        };
        for config in configs {
            servers.insert(config, None, cx);
        }
        servers
    }

    pub fn state(&self, id: &str) -> Option<&ServerState> {
        self.servers.iter().find(|s| s.config.id == id)
    }

    /// Server `id`'s client and endpoint generation, for requests made
    /// outside its poller (a guest overview's). `None` while it isn't
    /// polling ([`ServerState::halted`]) or once it is removed. An answer
    /// is for the server as it is only while the generation is unchanged.
    pub fn client_for(&self, id: &str) -> Option<(ApiClient, u64)> {
        let state = self.state(id).filter(|s| !s.halted())?;
        Some((state.client.clone()?, state.endpoint_gen))
    }

    /// In settings order.
    pub fn iter(&self) -> impl Iterator<Item = &ServerState> {
        self.servers.iter()
    }

    /// Where the secrets live. Blocking: read it off the UI thread.
    pub fn secrets(&self) -> Arc<dyn SecretStore> {
        self.secrets.clone()
    }

    /// [`ssh_address`] for `node` of server `server_id` as last polled.
    pub fn ssh_address(&self, server_id: &str, node: &str) -> Option<String> {
        let state = self.state(server_id)?;
        ssh_address(&state.config, &state.nodes, node)
    }

    /// `node`'s SSH address override, and its address without one, for the
    /// "Set SSH address…" form. `None` if the server is gone.
    pub fn address_parts(
        &self,
        server_id: &str,
        node: &str,
    ) -> Option<(Option<String>, Option<String>)> {
        let state = self.state(server_id)?;
        Some((
            state.config.node_overrides.get(node).cloned(),
            crate::tree_shell::derived_address(&state.config, &state.nodes, node),
        ))
    }

    /// Sets (or, with `None` or a blank one, clears) the SSH address of
    /// `node` of server `id`, and saves it. Polling goes on as it was.
    pub fn set_node_override(
        &mut self,
        id: &str,
        node: &str,
        address: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        let address = address.map(str::trim).filter(|a| !a.is_empty());
        let overrides = &mut state.config.node_overrides;
        match address {
            Some(a) => overrides.insert(node.to_owned(), a.to_owned()),
            None => overrides.remove(node),
        };
        let config = state.config.clone();
        self.save_settings(|s| {
            if let Some(server) = s.servers.iter_mut().find(|s| s.id == config.id) {
                server.node_overrides = config.node_overrides;
            }
        });
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// Sets the SSH user and address override of guest `vmid` of server
    /// `id`, and saves them. An empty `GuestSettings` removes the entry.
    /// Polling goes on as it was: settings alone never reconnect.
    pub fn set_guest_settings(
        &mut self,
        id: &str,
        vmid: u32,
        guest: GuestSettings,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        if guest.is_empty() {
            state.config.guests.remove(&vmid);
        } else {
            let trim = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
            state.config.guests.insert(
                vmid,
                GuestSettings {
                    user: trim(guest.user),
                    address: trim(guest.address),
                },
            );
        }
        let config = state.config.clone();
        self.save_settings(|s| {
            if let Some(server) = s.servers.iter_mut().find(|s| s.id == config.id) {
                server.guests = config.guests;
            }
        });
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// Saves the config to settings, stores the secret in Keychain (off the
    /// UI thread) and starts polling. An existing id is an
    /// [`update`](Self::update).
    pub fn add(&mut self, config: ServerConfig, secret: Secret, cx: &mut Context<Self>) {
        if self.state(&config.id).is_some() {
            self.update(config, Some(secret), cx);
            return;
        }
        self.save_settings(|s| s.upsert_server(config.clone()));
        let id = config.id.clone();
        self.insert(config, Some(secret), cx);
        cx.emit(ServersEvent::Changed(id));
        cx.notify();
    }

    /// Replaces a server's config (and its secret, if given) and saves.
    /// Reconnects only when the endpoint, token, secret or trust changed
    /// ([`needs_reconnect`]), which also resumes polling after a
    /// certificate problem; a label edit keeps the connection.
    pub fn update(&mut self, config: ServerConfig, secret: Option<Secret>, cx: &mut Context<Self>) {
        let id = config.id.clone();
        let Some(state) = self.state_mut(&id) else {
            return;
        };
        let reconnect = needs_reconnect(&state.config, &config, secret.is_some());
        let moved = state.config.endpoint() != config.endpoint();
        if moved {
            // Another server, perhaps: don't show the old one's data.
            state.resources.clear();
            state.nodes.clear();
            state.tasks.clear();
            state.quorum = None;
            state.last_ok = None;
            state.reset_for_endpoint();
        }
        state.config = config.clone();
        self.save_settings(|s| s.upsert_server(config));
        if reconnect {
            self.connect(&id, secret, cx);
        }
        if moved {
            cx.emit(ServersEvent::Reset(id.clone()));
        }
        cx.emit(ServersEvent::Changed(id));
        cx.notify();
    }

    /// Stops the server's poller at once, deletes its secret (off the UI
    /// thread) and removes it from settings.
    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(i) = self.servers.iter().position(|s| s.config.id == id) else {
            return;
        };
        // Drops its poll loop, connect and in-flight requests.
        self.servers.remove(i);
        let account = id.to_owned();
        // After any write still running for it ([`Self::keychain_job`]).
        drop(self.keychain_job(
            id,
            move |secrets| {
                if let Err(e) = secrets.delete(&account) {
                    eprintln!("xorp: could not delete the API token from Keychain: {e}");
                }
            },
            cx,
        ));
        self.save_settings(|s| {
            s.remove_server(id);
        });
        cx.emit(ServersEvent::Reset(id.to_owned()));
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// The user trusts the certificate `fp`: pin it, save, and reconnect.
    /// Only after a probe pinned to `fp` succeeded ([`retrust_pin`]).
    pub fn trust_presented(&mut self, id: &str, fp: Fingerprint, cx: &mut Context<Self>) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        state.config.record_trust(fp, false);
        self.save_trust(id, fp, false);
        self.connect(id, None, cx);
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// Makes `kind` due now for server `id` (unless it is in flight) and
    /// starts it if the server is polling.
    pub fn poll_now(&mut self, id: &str, kind: PollKind, cx: &mut Context<Self>) {
        if let Some(state) = self.state_mut(id) {
            state.clock.poll_now(kind, Instant::now());
            self.tick(id, cx);
        }
    }

    /// Sends `action` for guest `vmid` of server `id`, on tokio: marks it
    /// pending, and on the answer tracks the task (and polls resources at
    /// once) or clears the mark and emits [`ServersEvent::ActionFailed`].
    /// `Err` (nothing sent) when there is no client, the guest is unknown,
    /// or an action for it is already pending.
    pub fn power(
        &mut self,
        id: &str,
        vmid: u32,
        action: PowerAction,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (client, kind, call) = self.begin_guest_call(id, vmid)?;
        let node = call.node.clone();
        let mark = call.mark;
        let host = client.host().to_owned();
        let work = on_tokio(async move { client.power(&node, kind, vmid, action).await });
        let id = id.to_owned();
        let task_id = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = work.await.unwrap_or_else(|| Err(task_stopped(host)));
            let _ = this.update(cx, |servers, cx| {
                servers.on_power(&task_id, &call, result, cx)
            });
        });
        if let Some(state) = self.state_mut(&id) {
            state.power_requests.insert(mark, task);
        }
        cx.emit(ServersEvent::Changed(id.clone()));
        cx.notify();
        Ok(())
    }

    /// The checks before a call on guest `vmid` of server `id`, which then
    /// marks it pending: its client, kind, and the call (node, mark).
    /// `Err` (nothing marked) when there is no client, the guest is
    /// unknown, or an action for it is already pending.
    fn begin_guest_call(
        &mut self,
        id: &str,
        vmid: u32,
    ) -> Result<(ApiClient, GuestKind, PowerCall), String> {
        let Some(state) = self.state_mut(id) else {
            return Err("That server was removed.".to_owned());
        };
        let label = state.config.label.clone();
        let Some(client) = state
            .client
            .clone()
            .filter(|_| state.cert_problem.is_none())
        else {
            return Err(format!("Not connected to {label}."));
        };
        let Some((node, kind)) = state.resources.iter().find_map(|r| match r {
            Resource::Guest {
                vmid: v,
                node,
                kind,
                ..
            } if *v == vmid => Some((node.clone(), *kind)),
            _ => None,
        }) else {
            return Err(format!("{vmid} is no longer on {label}."));
        };
        let Some(mark) = state.mark_pending(vmid, Instant::now()) else {
            return Err(format!("An action on {vmid} is still running."));
        };
        let call = PowerCall {
            endpoint_gen: state.endpoint_gen,
            mark,
            node,
            vmid,
        };
        Ok((client, kind, call))
    }

    /// Saves `edit` to guest `vmid`'s config on server `id`, on tokio,
    /// marking the guest pending (busy) like [`Self::power`]. A QEMU
    /// answer is a task: it is tracked (the tasks panel shows it) and keeps
    /// the guest busy until it ends and settles; an LXC answer, or an
    /// error, clears the mark. The returned future gives the answer to the
    /// caller (the Config section), which shows errors and reloads.
    /// `Err` (nothing sent) as for [`Self::power`].
    pub fn save_config(
        &mut self,
        id: &str,
        vmid: u32,
        edit: ConfigEdit,
        cx: &mut Context<Self>,
    ) -> Result<impl Future<Output = Result<ConfigApplied, ApiError>> + use<>, String> {
        let (client, kind, call) = self.begin_guest_call(id, vmid)?;
        let node = call.node.clone();
        let mark = call.mark;
        let host = client.host().to_owned();
        let work = on_tokio(async move { client.set_guest_config(&node, kind, vmid, &edit).await });
        let stopped_host = host.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task_id = id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            let result = work.await.unwrap_or_else(|| Err(task_stopped(host)));
            let _ = this.update(cx, |servers, cx| {
                servers.on_config(&task_id, &call, &result, cx)
            });
            let _ = tx.send(result);
        });
        if let Some(state) = self.state_mut(id) {
            state.power_requests.insert(mark, task);
        }
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
        Ok(async move { rx.await.unwrap_or_else(|_| Err(task_stopped(stopped_host))) })
    }

    /// Sends snapshot `action` for guest `vmid` of server `id`, on tokio,
    /// exactly like [`Self::power`]: the guest is busy from now on; a task
    /// is tracked (the tasks panel shows it) and keeps it busy until it
    /// ends and settles; an error clears the mark and emits
    /// [`ServersEvent::ActionFailed`] (the workspace's notice). The returned
    /// future gives the caller (the Snapshots section) the task or the
    /// error's text, so it can reload once the task ends.
    /// `Err` (nothing sent) as for [`Self::power`].
    pub fn snapshot_action(
        &mut self,
        id: &str,
        vmid: u32,
        action: SnapshotAction,
        cx: &mut Context<Self>,
    ) -> Result<impl Future<Output = Result<Upid, String>> + use<>, String> {
        let (client, kind, call) = self.begin_guest_call(id, vmid)?;
        let node = call.node.clone();
        let mark = call.mark;
        let host = client.host().to_owned();
        let work = on_tokio(async move {
            match action {
                SnapshotAction::Create {
                    name,
                    description,
                    vmstate,
                } => {
                    client
                        .create_snapshot(&node, kind, vmid, &name, &description, vmstate)
                        .await
                }
                SnapshotAction::Rollback { name } => {
                    client.rollback_snapshot(&node, kind, vmid, &name).await
                }
                SnapshotAction::Delete { name } => {
                    client.delete_snapshot(&node, kind, vmid, &name).await
                }
            }
        });
        let stopped_host = host.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task_id = id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            let result = work.await.unwrap_or_else(|| Err(task_stopped(host)));
            let answer = this
                .update(cx, |servers, cx| {
                    servers.on_power(&task_id, &call, result, cx)
                })
                .ok()
                .flatten();
            if let Some(answer) = answer {
                let _ = tx.send(answer);
            }
        });
        if let Some(state) = self.state_mut(id) {
            state.power_requests.insert(mark, task);
        }
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
        Ok(async move {
            rx.await
                .unwrap_or_else(|_| Err(task_stopped(stopped_host).message()))
        })
    }

    fn on_config(
        &mut self,
        id: &str,
        call: &PowerCall,
        result: &Result<ConfigApplied, ApiError>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        state.power_requests.remove(&call.mark);
        if !state.apply_config(call, result, SystemTime::now(), Instant::now()) {
            return;
        }
        if matches!(result, Ok(ConfigApplied::Task(_))) {
            // The task's status is asked for on this tick and the next.
            self.tick(id, cx);
        }
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// Whether task `upid` of server `id` is tracked and still running.
    pub fn task_running(&self, id: &str, upid: &Upid) -> bool {
        self.state(id)
            .is_some_and(|s| s.tracked.iter().any(|t| t.upid == *upid && t.running()))
    }

    /// Takes a power or snapshot call's answer (see [`Self::power`]);
    /// `None` if it is for the server's old endpoint.
    fn on_power(
        &mut self,
        id: &str,
        call: &PowerCall,
        result: Result<Upid, ApiError>,
        cx: &mut Context<Self>,
    ) -> Option<Result<Upid, String>> {
        let state = self.state_mut(id)?;
        state.power_requests.remove(&call.mark);
        // `None`: for the server's old endpoint, nothing to show.
        let answer = state.apply_power(call, result, SystemTime::now(), Instant::now())?;
        match answer.clone() {
            Ok(upid) => {
                cx.emit(ServersEvent::ActionStarted {
                    server: id.to_owned(),
                    vmid: call.vmid,
                    upid,
                });
                // The task's status is asked for on the next ticks.
                self.poll_now(id, PollKind::Resources, cx);
            }
            Err(message) => cx.emit(ServersEvent::ActionFailed {
                server: id.to_owned(),
                vmid: call.vmid,
                message,
            }),
        }
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
        Some(answer)
    }

    /// Follows task `upid` on `node` of server `id` (status every second
    /// until it ends or is given up on). Pending marks are owned only
    /// through [`Self::power`].
    pub fn track_task(
        &mut self,
        id: &str,
        node: &str,
        upid: Upid,
        origin_vmid: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            state.track(node, upid, origin_vmid, SystemTime::now(), Instant::now());
            self.tick(id, cx);
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    /// Wants the log tail of task `upid` on `node` of server `id` (the
    /// panel's failed rows): asked for now, or once the server is polling.
    pub fn want_log(&mut self, id: &str, node: &str, upid: &Upid, cx: &mut Context<Self>) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        if state.want_log(node, upid) {
            self.tick(id, cx);
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    /// `{kind} {target}` for task `upid` of server `id`: `start 102 db`.
    pub fn task_title(&self, id: &str, upid: &Upid) -> String {
        let state = self.state(id);
        let tracked = state.and_then(|s| s.tracked.iter().find(|t| t.upid == *upid));
        let vmid = tracked.and_then(|t| t.vmid).map(|v| v.to_string());
        let node = tracked
            .map(|t| t.node.as_str())
            .or_else(|| upid.node())
            .unwrap_or_default();
        let (kind, target) = tasks::title_parts(
            id,
            node,
            upid.kind().unwrap_or("task"),
            vmid.as_deref().or_else(|| upid.id()),
            &|server, vmid| self.guest_name(server, vmid),
        );
        format!("{kind} {target}")
    }

    /// Guest `vmid`'s name on server `id`, as last polled.
    pub fn guest_name(&self, id: &str, vmid: u32) -> Option<String> {
        self.state(id)?.resources.iter().find_map(|r| match r {
            Resource::Guest {
                vmid: v,
                name: Some(name),
                ..
            } if *v == vmid => Some(name.clone()),
            _ => None,
        })
    }

    fn state_mut(&mut self, id: &str) -> Option<&mut ServerState> {
        self.servers.iter_mut().find(|s| s.config.id == id)
    }

    /// Tests: changes server `id`'s state in place.
    #[cfg(test)]
    pub(crate) fn edit_state_for_test(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut ServerState),
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            edit(state);
            cx.notify();
        }
    }

    /// Tests: server `id` halted on `problem`.
    #[cfg(test)]
    pub(crate) fn set_cert_problem_for_test(
        &mut self,
        id: &str,
        problem: CertProblem,
        cx: &mut Context<Self>,
    ) {
        self.edit_state_for_test(id, |s| s.cert_problem = Some(problem), cx);
    }

    /// Tests: stores `resources` as server `id`'s last poll answer.
    #[cfg(test)]
    pub(crate) fn set_resources_for_test(
        &mut self,
        id: &str,
        resources: Vec<Resource>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            state.resources = resources;
            state.resources_seq += 1;
            *state.answered.entry(PollKind::Resources).or_insert(0) += 1;
            cx.notify();
        }
    }

    /// Tests: stores `tasks` as server `id`'s last `/cluster/tasks` answer.
    #[cfg(test)]
    pub(crate) fn set_tasks_for_test(
        &mut self,
        id: &str,
        tasks: Vec<TaskSummary>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            state.tasks = tasks;
            *state.answered.entry(PollKind::Tasks).or_insert(0) += 1;
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    /// Tests: stores `nodes` as server `id`'s last `/cluster/status` answer.
    #[cfg(test)]
    pub(crate) fn set_nodes_for_test(
        &mut self,
        id: &str,
        nodes: Vec<ClusterNode>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            state.nodes = nodes;
            *state.answered.entry(PollKind::Status).or_insert(0) += 1;
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    /// Tests: stores `quorum` as server `id`'s last `/cluster/status` quorum.
    #[cfg(test)]
    pub(crate) fn set_quorum_for_test(
        &mut self,
        id: &str,
        quorum: Option<Quorum>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            state.quorum = quorum;
            *state.answered.entry(PollKind::Status).or_insert(0) += 1;
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    /// Tests: server `id` now points elsewhere, as an edit would, without
    /// the `Reset` event.
    #[cfg(test)]
    pub(crate) fn bump_endpoint_gen_for_test(&mut self, id: &str, cx: &mut Context<Self>) {
        self.edit_state_for_test(
            id,
            |state| {
                state.endpoint_gen += 1;
                state.mark_answered_baseline();
            },
            cx,
        );
    }

    /// Tests: emits `event` as if the registry had.
    #[cfg(test)]
    pub(crate) fn emit_for_test(&mut self, event: ServersEvent, cx: &mut Context<Self>) {
        cx.emit(event);
        cx.notify();
    }

    /// Tests: gives server `id` a client for its configured endpoint
    /// (which should be a local port) and trust, as if it had connected.
    #[cfg(test)]
    pub(crate) fn set_client_for_test(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(state) = self.state_mut(id) {
            let (client, _observer) = ApiClient::new(
                state.config.endpoint(),
                Secret::new("test-secret"),
                state.config.trust(),
            )
            .expect("a client");
            state.client = Some(client);
            state.connecting = false;
            state.setup_error = None;
            cx.notify();
        }
    }

    /// Tests: marks `vmid` of server `id` pending.
    #[cfg(test)]
    pub(crate) fn mark_pending_for_test(&mut self, id: &str, vmid: u32, cx: &mut Context<Self>) {
        if let Some(state) = self.state_mut(id) {
            state.mark_pending(vmid, Instant::now());
            cx.notify();
        }
    }

    /// Adds a server's state and poll loop, and connects it.
    fn insert(&mut self, config: ServerConfig, secret: Option<Secret>, cx: &mut Context<Self>) {
        let id = config.id.clone();
        let mut state = ServerState::new(config, Instant::now());
        let loop_id = id.clone();
        state._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let alive = this.update(cx, |servers, cx| servers.tick(&loop_id, cx));
                if !matches!(alive, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(TICK).await;
            }
        }));
        self.servers.push(state);
        self.connect(&id, secret, cx);
    }

    /// (Re)builds server `id`'s client off the UI thread: stores `secret`
    /// if given, reads the secret, builds the client. Polling (from the
    /// probe) starts when it is done.
    fn connect(&mut self, id: &str, secret: Option<Secret>, cx: &mut Context<Self>) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        let connect_gen = state.begin_connect(Instant::now());
        let config = state.config.clone();
        let job = self.keychain_job(
            id,
            move |secrets| build_client(&config, secrets, secret),
            cx,
        );
        let state_id = id.to_owned();
        let id = id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            // `None`: the registry is gone.
            let Some(result) = job.await else {
                return;
            };
            let _ = this.update(cx, |servers, cx| {
                let Some(state) = servers.state_mut(&id) else {
                    return;
                };
                if let Err(e) = &result {
                    eprintln!("xorp: {}", e.message());
                }
                if state.finish_connect(connect_gen, result) {
                    servers.tick(&id, cx);
                    cx.emit(ServersEvent::Changed(id.clone()));
                    cx.notify();
                }
            });
        });
        if let Some(state) = self.state_mut(&state_id) {
            state.connect_task = Some(task);
        }
    }

    /// Runs `job` on the secret store off the UI thread, after every
    /// earlier Keychain job for `account` has finished. The returned future
    /// gives its result (`None` if the registry was dropped first); the job
    /// runs whether or not it is awaited.
    fn keychain_job<T, F>(
        &mut self,
        account: &str,
        job: F,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Option<T>> + use<T, F>
    where
        T: Send + 'static,
        F: FnOnce(&dyn SecretStore) -> T + Send + 'static,
    {
        let before = self.keychain.remove(account);
        let secrets = self.secrets.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = cx.background_spawn(async move {
            if let Some(before) = before {
                before.await;
            }
            let _ = tx.send(job(secrets.as_ref()));
        });
        self.keychain.insert(account.to_owned(), task);
        async move { rx.await.ok() }
    }

    /// Starts every due request of server `id`. `false` once the server is
    /// gone, which ends its loop.
    fn tick(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.tick_at(id, Instant::now(), cx)
    }

    /// [`Self::tick`] at `now`.
    fn tick_at(&mut self, id: &str, now: Instant, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.state_mut(id) else {
            return false;
        };
        let given_up = state.expire_tracked(now);
        if state.expire_pending(now) || !given_up.is_empty() {
            for end in given_up {
                cx.emit(ServersEvent::TaskFinished {
                    server: id.to_owned(),
                    upid: end.upid,
                    outcome: end.outcome,
                });
            }
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
        if state.halted() {
            return true;
        }
        let Some(client) = state.client.clone() else {
            return true;
        };
        let connect_gen = state.connect_gen;
        for kind in PollKind::ALL {
            if !state.clock.due(kind, now) {
                continue;
            }
            state.start_kind(kind, now);
            let work = request(client.clone(), kind);
            let id = id.to_owned();
            let task = cx.spawn(async move |this, cx| {
                let job = work.await;
                let _ = this.update(cx, |servers, cx| {
                    servers.on_job(&id, connect_gen, kind, job, cx)
                });
            });
            state.requests.insert(kind, task);
        }
        for (node, upid) in state.tasks_to_poll() {
            let client = client.clone();
            let host = client.host().to_owned();
            let key = upid.0.clone();
            let ask = upid.clone();
            let work = on_tokio(async move { client.task_status(&node, &ask).await });
            let id = id.to_owned();
            let task = cx.spawn(async move |this, cx| {
                let result = work.await.unwrap_or_else(|| Err(task_stopped(host)));
                let _ = this.update(cx, |servers, cx| {
                    servers.on_task_status(&id, connect_gen, &upid, result, cx)
                });
            });
            state.task_requests.insert(key, task);
        }
        for (node, upid) in state.take_log_queue() {
            let client = client.clone();
            let host = client.host().to_owned();
            let key = upid.0.clone();
            let (ask_node, ask) = (node.clone(), upid.clone());
            let work =
                on_tokio(async move { client.task_log(&ask_node, &ask, LOG_FETCH_LIMIT).await });
            let id = id.to_owned();
            let task = cx.spawn(async move |this, cx| {
                let result = work.await.unwrap_or_else(|| Err(task_stopped(host)));
                let _ = this.update(cx, |servers, cx| {
                    servers.on_log(&id, connect_gen, &upid, result, cx)
                });
            });
            state.log_requests.insert(key, (node, task));
        }
        true
    }

    fn on_log(
        &mut self,
        id: &str,
        connect_gen: u64,
        upid: &Upid,
        result: Result<Vec<String>, ApiError>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        if state.connect_gen != connect_gen {
            return;
        }
        if state.apply_log(upid, result) {
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    fn on_task_status(
        &mut self,
        id: &str,
        connect_gen: u64,
        upid: &Upid,
        result: Result<TaskStatus, ApiError>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        if state.connect_gen != connect_gen {
            return;
        }
        state.task_requests.remove(&upid.0);
        if let Some(end) = state.apply_task_status(upid, result, Instant::now()) {
            cx.emit(ServersEvent::TaskFinished {
                server: id.to_owned(),
                upid: end.upid,
                outcome: end.outcome,
            });
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    fn on_job(
        &mut self,
        id: &str,
        connect_gen: u64,
        kind: PollKind,
        job: Job,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        if state.connect_gen != connect_gen {
            return;
        }
        let outcome = state.apply_job(kind, job, SystemTime::now(), Instant::now());
        if let Some(fp) = outcome.record_trust {
            self.save_trust(id, fp, true);
            // A new client, so the recorded trust is the one checked against.
            self.connect(id, None, cx);
        }
        // A trust just recorded reconnects, which clears the problem: it
        // would be stale.
        if let Some(problem) = outcome
            .cert_problem
            .filter(|_| outcome.record_trust.is_none())
        {
            cx.emit(ServersEvent::CertProblem(id.to_owned(), problem));
        }
        if outcome.changed || outcome.record_trust.is_some() {
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    /// Records `fp` as server `id`'s certificate in the settings file.
    fn save_trust(&self, id: &str, fp: Fingerprint, by_system: bool) {
        self.save_settings(|s| {
            if let Some(server) = s.servers.iter_mut().find(|s| s.id == id) {
                server.record_trust(fp, by_system);
            }
        });
    }

    /// Loads the settings file, applies `change` and saves it. An
    /// unreadable file is left alone (logged).
    fn save_settings(&self, change: impl FnOnce(&mut Settings)) {
        let Some(path) = &self.settings_path else {
            return;
        };
        let mut settings = match Settings::load(path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("xorp: not saving servers: {e}");
                return;
            }
        };
        change(&mut settings);
        if let Err(e) = settings.save(path) {
            eprintln!("xorp: could not save {}: {e}", path.display());
        }
    }
}

/// Runs one poll job on tokio. `Status` probes first and only asks for
/// `/cluster/status` if the probe succeeded.
fn request(client: ApiClient, kind: PollKind) -> impl Future<Output = Job> {
    let host = client.host().to_owned();
    let work = on_tokio(async move {
        match kind {
            PollKind::Resources => {
                Job::Poll(client.cluster_resources().await.map(PollData::Resources))
            }
            PollKind::Tasks => Job::Poll(client.cluster_tasks().await.map(PollData::Tasks)),
            PollKind::Status => match client.probe().await {
                Err(e) => Job::Status(Err(e)),
                Ok((_version, observed)) => {
                    Job::Status(Ok((observed, client.cluster_status().await)))
                }
            },
        }
    });
    async move {
        work.await.unwrap_or_else(|| match kind {
            PollKind::Status => Job::Status(Err(task_stopped(host))),
            _ => Job::Poll(Err(task_stopped(host))),
        })
    }
}

/// Connects with a throwaway client and asks for `/version` over a fresh
/// handshake, on tokio: the add-server flow's check. On `Ok`, the observed
/// trust says what to record.
pub fn probe(
    endpoint: Endpoint,
    secret: Secret,
    trust: CertTrust,
) -> impl Future<Output = Result<(Version, ObservedTrust), ApiError>> {
    let host = endpoint.host.clone();
    let work = on_tokio(async move {
        let (client, _observer) = ApiClient::new(endpoint, secret, trust)?;
        client.probe().await
    });
    async move { work.await.unwrap_or_else(|| Err(task_stopped(host))) }
}

/// Whether `update` from `old` to `new` must rebuild the client: a new
/// secret, endpoint (host, port, token ID) or trust. A label edit doesn't.
fn needs_reconnect(old: &ServerConfig, new: &ServerConfig, new_secret: bool) -> bool {
    new_secret
        || old.endpoint() != new.endpoint()
        || old.token_id != new.token_id
        || old.trust() != new.trust()
}

/// What "Trust new certificate…" offers for a server halted on
/// `problem`: the expected and presented fingerprints of a changed
/// certificate. Never an untrusted one: an added server's certificate is
/// pinned or was system-trusted, so a refusal is always a mismatch
/// (downgrade protection), and an `Untrusted` here would mean the server
/// lost its record, which only the edit form's prompt may trust.
pub fn retrust_offer(problem: Option<&CertProblem>) -> Option<(Fingerprint, Fingerprint)> {
    match problem? {
        CertProblem::Mismatch {
            expected,
            presented,
        } => Some((*expected, *presented)),
        CertProblem::Untrusted { .. } => None,
    }
}

/// The certificate to pin after "Trust new certificate…": `shown`, the
/// presented fingerprint the prompt showed, once a probe pinned to it
/// succeeded (`probed`, else its error text) and recorded exactly that
/// certificate. A probe that saw another, or none, pins nothing.
/// Failure texts start with `Nothing was trusted: `.
pub fn retrust_pin(
    shown: Fingerprint,
    probed: Result<ObservedTrust, String>,
) -> Result<Fingerprint, String> {
    let refused = |why: String| format!("Nothing was trusted: {why}");
    let observed = probed.map_err(refused)?;
    match observed.presented {
        Some(fp) if fp == shown => Ok(shown),
        Some(fp) => Err(refused(format!(
            "the server presented {fp}, not the certificate shown ({shown})."
        ))),
        None => Err(refused(
            "the check saw no certificate, so it confirmed nothing.".to_owned(),
        )),
    }
}

/// Whether a re-trust probe sent to `endpoint` still applies to the server
/// as it is now (`current`, `None` if removed): not if it was removed or
/// edited to another endpoint meanwhile.
pub fn retrust_applies(current: Option<&ServerConfig>, endpoint: &Endpoint) -> bool {
    current.is_some_and(|c| c.endpoint() == *endpoint)
}

pub(crate) fn task_stopped(host: String) -> ApiError {
    ApiError::Connect {
        host,
        detail: "the request task stopped".into(),
    }
}

/// Runs `work` on the tokio runtime. The returned future (awaited from a
/// GPUI task) yields its output, or `None` if it panicked; dropping it
/// aborts the work.
pub(crate) fn on_tokio<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> impl Future<Output = Option<T>> {
    AbortOnDrop(runtime::tokio().spawn(work))
}

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Future for AbortOnDrop<T> {
    type Output = Option<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Option<T>> {
        Pin::new(&mut self.0).poll(cx).map(Result::ok)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proxmox_api::MemorySecrets;

    use super::*;

    fn config(id: &str) -> ServerConfig {
        ServerConfig {
            id: id.into(),
            label: "Lab".into(),
            host: "pve.lan".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
            cert_sha256: None,
            cert_system_trusted: false,
            node_overrides: BTreeMap::new(),
            guests: BTreeMap::new(),
        }
    }

    fn node(name: &str, ip: Option<&str>, local: bool) -> ClusterNode {
        ClusterNode {
            name: name.into(),
            ip: ip.map(Into::into),
            local,
            online: true,
        }
    }

    fn system(fp: Fingerprint) -> ObservedTrust {
        ObservedTrust {
            presented: Some(fp),
            problem: None,
            accepted_by_system: true,
        }
    }

    fn timeout() -> ApiError {
        ApiError::Timeout {
            host: "pve.lan".into(),
        }
    }

    fn unauthorized() -> ApiError {
        ApiError::Unauthorized {
            host: "pve.lan".into(),
        }
    }

    fn cert(problem: &CertProblem) -> ApiError {
        ApiError::Cert {
            host: "pve.lan".into(),
            problem: problem.clone(),
        }
    }

    fn apply(state: &mut ServerState, kind: PollKind, job: Job) -> Outcome {
        state.start_kind(kind, Instant::now());
        state.apply_job(kind, job, SystemTime::now(), Instant::now())
    }

    fn ok_status(observed: ObservedTrust, nodes: Vec<ClusterNode>) -> Job {
        Job::Status(Ok((
            observed,
            Ok(ClusterStatus {
                nodes,
                quorum: None,
            }),
        )))
    }

    #[test]
    fn answered_counts_each_kind() {
        let mut s = ServerState::new(config("a"), Instant::now());
        assert_eq!(s.answered(PollKind::Status), 0);
        apply(
            &mut s,
            PollKind::Status,
            ok_status(ObservedTrust::default(), vec![node("pve1", None, true)]),
        );
        assert_eq!(s.answered(PollKind::Status), 1);
        assert_eq!(s.answered(PollKind::Resources), 0);
        assert_eq!(s.answered(PollKind::Tasks), 0);
        apply(&mut s, PollKind::Status, Job::Status(Err(timeout())));
        apply(&mut s, PollKind::Resources, Job::Poll(Err(timeout())));
        assert_eq!(s.answered(PollKind::Status), 1);
        assert_eq!(s.answered(PollKind::Resources), 0);
        apply(
            &mut s,
            PollKind::Tasks,
            Job::Poll(Ok(PollData::Tasks(Vec::new()))),
        );
        assert_eq!(s.answered(PollKind::Tasks), 1);
        assert_eq!(s.answered(PollKind::Status), 1);
    }

    fn message(s: &ServerState) -> Option<String> {
        s.error_message()
    }

    #[test]
    fn success_stores_data_and_reports_only_changes() {
        let mut s = ServerState::new(config("a"), Instant::now());
        let nodes = vec![node("pve1", Some("10.0.0.1"), true)];
        let none = ObservedTrust::default();

        let out = apply(
            &mut s,
            PollKind::Status,
            ok_status(none.clone(), nodes.clone()),
        );
        assert_eq!(
            out,
            Outcome {
                changed: true,
                ..Outcome::default()
            }
        );
        assert_eq!(s.nodes, nodes);
        assert!(s.last_ok.is_some() && !s.stale && s.error().is_none());
        assert!(!s.clock.in_flight(PollKind::Status));

        let out = apply(&mut s, PollKind::Status, ok_status(none, nodes.clone()));
        assert!(!out.changed, "same data: no re-render");

        let out = apply(
            &mut s,
            PollKind::Tasks,
            Job::Poll(Ok(PollData::Tasks(Vec::new()))),
        );
        assert!(!out.changed, "empty tasks into empty tasks");
        assert_eq!(s.nodes, nodes, "other kinds untouched");
    }

    #[test]
    fn a_successful_probe_opens_the_clock() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        assert!(!s.clock.due(PollKind::Resources, t0));

        // A failed probe keeps it shut and backs off.
        apply(&mut s, PollKind::Status, Job::Status(Err(timeout())));
        assert!(!s.clock.is_open());
        assert!(s.stale);

        // A probe that succeeds opens it, even if /cluster/status fails.
        let job = Job::Status(Ok((ObservedTrust::default(), Err(timeout()))));
        apply(&mut s, PollKind::Status, job);
        assert!(s.clock.is_open());
        assert!(s.clock.due(PollKind::Resources, Instant::now()));
    }

    #[test]
    fn failure_keeps_data_and_marks_stale() {
        let mut s = ServerState::new(config("a"), Instant::now());
        let nodes = vec![node("pve1", Some("10.0.0.1"), true)];
        apply(
            &mut s,
            PollKind::Status,
            ok_status(ObservedTrust::default(), nodes.clone()),
        );

        let out = apply(&mut s, PollKind::Resources, Job::Poll(Err(timeout())));
        assert!(out.changed);
        assert_eq!(out.record_trust, None);
        assert_eq!(out.cert_problem, None);
        assert!(s.stale);
        assert_eq!(
            message(&s).as_deref(),
            Some("pve.lan didn't answer within 10 seconds.")
        );
        assert_eq!(s.nodes, nodes, "data kept");

        let out = apply(&mut s, PollKind::Resources, Job::Poll(Err(timeout())));
        assert!(!out.changed, "same failure again: nothing new to show");

        let out = apply(&mut s, PollKind::Resources, Job::Poll(Err(unauthorized())));
        assert!(out.changed, "a different error is shown");

        let out = apply(
            &mut s,
            PollKind::Resources,
            Job::Poll(Ok(PollData::Resources(Vec::new()))),
        );
        assert!(
            out.changed,
            "recovery clears the error even with the same data"
        );
        assert!(!s.stale && s.error().is_none());
    }

    #[test]
    fn errors_are_per_kind() {
        let mut s = ServerState::new(config("a"), Instant::now());
        let tasks_ok = || Job::Poll(Ok(PollData::Tasks(Vec::new())));

        let out = apply(&mut s, PollKind::Resources, Job::Poll(Err(timeout())));
        assert!(out.changed && s.stale);

        // Another kind succeeding doesn't clear resources' failure.
        let out = apply(&mut s, PollKind::Tasks, tasks_ok());
        assert!(!out.changed, "no flapping");
        assert!(s.stale);
        assert_eq!(
            message(&s).as_deref(),
            Some("pve.lan didn't answer within 10 seconds.")
        );
        let out = apply(&mut s, PollKind::Resources, Job::Poll(Err(timeout())));
        assert!(!out.changed);
        let out = apply(&mut s, PollKind::Tasks, tasks_ok());
        assert!(!out.changed);

        // Tasks failing too: the first failing kind's (resources') error is
        // still shown.
        let out = apply(&mut s, PollKind::Tasks, Job::Poll(Err(unauthorized())));
        assert!(!out.changed, "shown error and staleness unchanged");
        let out = apply(
            &mut s,
            PollKind::Resources,
            Job::Poll(Ok(PollData::Resources(Vec::new()))),
        );
        assert!(out.changed, "now tasks' error shows");
        assert!(s.stale);
        assert!(message(&s).unwrap().contains("rejected the API token"));
        let out = apply(&mut s, PollKind::Tasks, tasks_ok());
        assert!(out.changed);
        assert!(!s.stale && s.error().is_none());
    }

    #[test]
    fn failures_back_off_through_the_clock() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.clock.started(PollKind::Status, t0);
        s.apply_job(
            PollKind::Status,
            Job::Status(Err(timeout())),
            SystemTime::now(),
            t0,
        );
        assert!(!s.clock.due(PollKind::Status, t0 + Duration::from_secs(4)));
        assert!(s.clock.due(PollKind::Status, t0 + Duration::from_secs(5)));
    }

    #[test]
    fn trust_is_recorded_only_from_a_successful_probe() {
        let a = Fingerprint::of_der(b"a");
        let b = Fingerprint::of_der(b"b");

        // First contact (Unknown): recorded as system-trusted.
        let mut s = ServerState::new(config("x"), Instant::now());
        let out = apply(&mut s, PollKind::Status, ok_status(system(a), Vec::new()));
        assert_eq!(out.record_trust, Some(a));
        assert_eq!(s.config.trust(), CertTrust::System { last: a });

        // Same certificate again: nothing to save.
        let out = apply(&mut s, PollKind::Status, ok_status(system(a), Vec::new()));
        assert_eq!(out.record_trust, None);

        // A renewal the system trusts: recorded, even if /cluster/status
        // then fails (the probe itself succeeded).
        let job = Job::Status(Ok((system(b), Err(timeout()))));
        let out = apply(&mut s, PollKind::Status, job);
        assert_eq!(out.record_trust, Some(b));
        assert_eq!(s.config.trust(), CertTrust::System { last: b });

        // Not accepted by the system (a pin matched): nothing recorded.
        let mut p = ServerState::new(config("p"), Instant::now());
        p.config.record_trust(a, false);
        let pinned = ObservedTrust {
            accepted_by_system: false,
            ..system(a)
        };
        let out = apply(&mut p, PollKind::Status, ok_status(pinned, Vec::new()));
        assert_eq!(out.record_trust, None);
        assert_eq!(p.config.trust(), CertTrust::Pinned(a));

        // No presented fingerprint: nothing.
        let mut u = ServerState::new(config("u"), Instant::now());
        let blank = ObservedTrust {
            presented: None,
            ..system(a)
        };
        let out = apply(&mut u, PollKind::Status, ok_status(blank, Vec::new()));
        assert_eq!(out.record_trust, None);

        // A failed probe carries no record at all.
        let out = apply(&mut u, PollKind::Status, Job::Status(Err(timeout())));
        assert_eq!(out.record_trust, None);
        assert_eq!(u.config.trust(), CertTrust::Unknown);
    }

    #[test]
    fn poll_results_never_record_trust() {
        let mut s = ServerState::new(config("x"), Instant::now());
        s.clock.opened();
        let jobs = [
            (
                PollKind::Resources,
                Job::Poll(Ok(PollData::Resources(Vec::new()))),
            ),
            (PollKind::Tasks, Job::Poll(Ok(PollData::Tasks(Vec::new())))),
            (PollKind::Resources, Job::Poll(Err(timeout()))),
        ];
        for (kind, job) in jobs {
            assert_eq!(apply(&mut s, kind, job).record_trust, None);
            assert_eq!(s.config.trust(), CertTrust::Unknown);
        }
    }

    #[test]
    fn cert_error_halts_once_until_reconnected() {
        let a = Fingerprint::of_der(b"a");
        let mut s = ServerState::new(config("x"), Instant::now());
        let g = s.begin_connect(Instant::now());
        let secrets = MemorySecrets::new();
        secrets.set("x", &Secret::new("s3cret")).unwrap();
        assert!(s.finish_connect(g, build_client(&s.config.clone(), &secrets, None)));
        assert!(!s.halted());

        let problem = CertProblem::Untrusted { presented: a };
        let out = apply(&mut s, PollKind::Status, Job::Status(Err(cert(&problem))));
        assert_eq!(out.cert_problem, Some(problem.clone()));
        assert!(out.changed);
        assert_eq!(s.cert_problem, Some(problem.clone()));
        assert!(s.halted(), "no more polling against a refused certificate");
        let shown = message(&s);
        assert!(shown.as_deref().unwrap().contains("doesn't trust"));

        // Late answers while halted: no second event, the error is kept.
        let out = apply(&mut s, PollKind::Status, Job::Status(Err(cert(&problem))));
        assert_eq!(out, Outcome::default());
        let out = apply(&mut s, PollKind::Resources, Job::Poll(Err(timeout())));
        assert_eq!(out, Outcome::default());
        assert_eq!(message(&s), shown);

        // Trusting it (or editing the server) reconnects and resumes.
        s.config.record_trust(a, false);
        let g = s.begin_connect(Instant::now());
        assert!(s.halted(), "connecting");
        assert!(s.cert_problem.is_none() && s.error().is_none());
        assert!(s.finish_connect(g, build_client(&s.config.clone(), &secrets, None)));
        assert!(!s.halted());
        assert!(
            s.clock.due(PollKind::Status, Instant::now()),
            "probe on connect"
        );
        assert!(
            !s.clock.due(PollKind::Resources, Instant::now()),
            "after it"
        );
    }

    #[test]
    fn a_stale_connect_is_ignored() {
        let secrets = MemorySecrets::new();
        let mut s = ServerState::new(config("x"), Instant::now());
        let old = s.begin_connect(Instant::now());
        let new = s.begin_connect(Instant::now());
        assert!(!s.finish_connect(
            old,
            Err(ServerError::NoSecret {
                label: "Lab".into()
            })
        ));
        assert!(s.connecting && s.error().is_none());
        secrets.set("x", &Secret::new("s3cret")).unwrap();
        assert!(s.finish_connect(new, build_client(&config("x"), &secrets, None)));
        assert!(!s.connecting && s.client.is_some());
    }

    #[test]
    fn missing_secret_does_not_poll() {
        let secrets = MemorySecrets::new();
        let mut s = ServerState::new(config("x"), Instant::now());
        let g = s.begin_connect(Instant::now());
        s.finish_connect(g, build_client(&config("x"), &secrets, None));
        assert!(s.halted());
        assert!(s.client.is_none());
        assert_eq!(
            message(&s).as_deref(),
            Some("No API token in Keychain for Lab. Edit the server to add it.")
        );
    }

    #[test]
    fn build_client_stores_a_new_secret_first() {
        let secrets = MemorySecrets::new();
        assert!(build_client(&config("x"), &secrets, Some(Secret::new("s3cret"))).is_ok());
        assert_eq!(secrets.get("x").unwrap().unwrap().expose(), "s3cret");
        assert!(build_client(&config("x"), &secrets, None).is_ok());
    }

    #[test]
    fn bad_host_is_an_error_not_a_client() {
        let secrets = MemorySecrets::new();
        secrets.set("x", &Secret::new("s3cret")).unwrap();
        let mut c = config("x");
        c.host = "bad host/name".into();
        assert!(matches!(
            build_client(&c, &secrets, None),
            Err(ServerError::Api(ApiError::Connect { .. }))
        ));
    }

    /// A real loop against a local listener that never answers: removing
    /// the server mid-request drops its state, settings entry and secret,
    /// and aborts the request (the connection closes).
    #[test]
    fn remove_while_a_request_is_in_flight_leaves_nothing_behind() {
        use std::io::Read;
        use std::sync::mpsc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted) = mpsc::channel();
        let (closed_tx, closed) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            accepted_tx.send(()).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut buf = [0u8; 4096];
            // Read the ClientHello and wait, never answering, until the
            // client closes (0) or resets (Err).
            while let Ok(n) = conn.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
            let _ = closed_tx.send(());
        });

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut c = config("x");
        c.host = "127.0.0.1".into();
        c.port = port;
        let mut settings = Settings::default();
        settings.upsert_server(c);
        settings.save(&path).unwrap();
        let secrets = Arc::new(MemorySecrets::new());
        secrets.set("x", &Secret::new("s3cret")).unwrap();

        let mut cx = gpui::TestAppContext::single();
        let store: Arc<dyn SecretStore> = secrets.clone();
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        cx.run_until_parked();
        accepted
            .recv_timeout(Duration::from_secs(10))
            .expect("the status probe connected");
        servers.read_with(&cx, |s, _| {
            let state = s.state("x").unwrap();
            assert!(!state.connecting && state.client.is_some());
            assert!(state.clock.in_flight(PollKind::Status));
            assert!(state.requests.contains_key(&PollKind::Status));
        });

        servers.update(&mut cx, |s, cx| s.remove("x", cx));
        cx.run_until_parked();
        servers.read_with(&cx, |s, _| {
            assert!(s.state("x").is_none());
            assert_eq!(s.iter().count(), 0);
        });
        assert!(Settings::load(&path).unwrap().servers.is_empty());
        assert!(secrets.get("x").unwrap().is_none(), "secret deleted");
        // Well inside the 10 s request timeout: the abort closed it.
        closed
            .recv_timeout(Duration::from_secs(3))
            .expect("the in-flight request was aborted");
    }

    fn upid(n: u32) -> Upid {
        Upid(format!(
            "UPID:pve1:0000{n:04X}:00000000:00000000:qmstop:102:root@pam!xorp:"
        ))
    }

    fn status(running: bool, exit: Option<&str>) -> TaskStatus {
        TaskStatus {
            running,
            exitstatus: exit.map(Into::into),
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A power call for `vmid` on the server's current endpoint, with the
    /// mark it set.
    fn call(s: &ServerState, mark: u64, vmid: u32) -> PowerCall {
        PowerCall {
            endpoint_gen: s.endpoint_gen,
            mark,
            node: "pve1".into(),
            vmid,
        }
    }

    /// Marks `vmid` pending and answers its power call with `upid`.
    fn act(s: &mut ServerState, vmid: u32, upid: Upid, now: Instant) {
        let mark = s.mark_pending(vmid, now).unwrap();
        let c = call(s, mark, vmid);
        assert_eq!(
            s.apply_power(&c, Ok(upid.clone()), SystemTime::now(), now),
            Some(Ok(upid))
        );
    }

    /// A config save's answer: a QEMU task is tracked and owns the mark
    /// (the guest stays busy until it settles); LXC's at-once answer and a
    /// failure clear it; an old endpoint's answer changes nothing.
    #[test]
    fn config_save_answer_owns_or_clears_the_mark() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("x"), t0);
        let upid = Upid("UPID:pve1:1:2:3:qmconfig:101:root@pam:".into());
        let mark = s.mark_pending(101, t0).unwrap();
        let c = call(&s, mark, 101);
        let task = Ok(ConfigApplied::Task(upid.clone()));
        assert!(s.apply_config(&c, &task, SystemTime::now(), t0));
        assert!(s.pending.contains(&101));
        assert!(
            s.tracked
                .iter()
                .any(|t| t.upid == upid && t.vmid == Some(101))
        );
        assert_eq!(s.pending_marks[&101].owner.as_ref(), Some(&upid));

        let mark = s.mark_pending(200, t0).unwrap();
        let c = call(&s, mark, 200);
        assert!(s.apply_config(&c, &Ok(ConfigApplied::Done), SystemTime::now(), t0));
        assert!(!s.pending.contains(&200));

        let mark = s.mark_pending(201, t0).unwrap();
        let c = call(&s, mark, 201);
        let failed = Err(ApiError::Timeout { host: "h".into() });
        assert!(s.apply_config(&c, &failed, SystemTime::now(), t0));
        assert!(!s.pending.contains(&201));

        let mark = s.mark_pending(202, t0).unwrap();
        let mut old = call(&s, mark, 202);
        old.endpoint_gen += 1;
        assert!(!s.apply_config(&old, &Ok(ConfigApplied::Done), SystemTime::now(), t0));
        assert!(s.pending.contains(&202));
    }

    /// A resources answer requested at `started`, in at `done`.
    fn resources(s: &mut ServerState, started: Instant, done: Instant) -> Outcome {
        s.start_kind(PollKind::Resources, started);
        let job = Job::Poll(Ok(PollData::Resources(Vec::new())));
        s.apply_job(PollKind::Resources, job, SystemTime::now(), done)
    }

    #[test]
    fn pending_set_clear_and_timeout() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        assert!(s.mark_pending(102, t0).is_some());
        assert_eq!(s.mark_pending(102, t0), None, "already pending");
        assert!(s.pending.contains(&102));
        assert!(s.clear_pending(102));
        assert!(!s.clear_pending(102));
        assert!(s.pending.is_empty());

        let a = s.mark_pending(102, t0).unwrap();
        let b = s.mark_pending(103, t0 + secs(60)).unwrap();
        assert_ne!(a, b, "mark ids are unique");
        assert!(!s.expire_pending(t0 + PENDING_TIMEOUT - Duration::from_millis(1)));
        assert_eq!(s.pending, HashSet::from([102, 103]));
        assert!(s.expire_pending(t0 + PENDING_TIMEOUT), "102 timed out");
        assert_eq!(s.pending, HashSet::from([103]));
        assert!(!s.expire_pending(t0 + PENDING_TIMEOUT));
        assert!(s.expire_pending(t0 + PENDING_TIMEOUT + secs(60)));
        assert!(s.pending.is_empty());

        // Cleared then marked again: a fresh timeout.
        s.mark_pending(102, t0);
        s.clear_pending(102);
        s.mark_pending(102, t0 + secs(100));
        assert!(!s.expire_pending(t0 + PENDING_TIMEOUT));
        assert!(s.pending.contains(&102));
    }

    #[test]
    fn power_error_clears_pending_with_its_message() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        let mark = s.mark_pending(102, t0).unwrap();
        let forbidden = ApiError::Forbidden {
            host: "pve.lan".into(),
            reason: "Permission check failed (/vms/102, VM.PowerMgmt)".into(),
        };
        let c = call(&s, mark, 102);
        let out = s.apply_power(&c, Err(forbidden), SystemTime::now(), t0);
        assert_eq!(
            out,
            Some(Err("The API token can't do that on pve.lan: \
                 Permission check failed (/vms/102, VM.PowerMgmt)"
                .into()))
        );
        assert!(s.pending.is_empty());
        assert!(s.tracked.is_empty());
    }

    #[test]
    fn tracked_task_lifecycle() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        act(&mut s, 102, upid(1), t0);
        assert!(s.pending.contains(&102), "pending until the task ends");
        assert_eq!(s.tracked.len(), 1);
        let t = &s.tracked[0];
        assert_eq!(
            (t.server.as_str(), t.node.as_str(), t.vmid),
            ("a", "pve1", Some(102))
        );
        assert!(t.running() && !t.ok());
        assert_eq!(s.tasks_to_poll(), vec![("pve1".to_owned(), upid(1))]);

        // The same UPID again is not tracked twice.
        s.track("pve1", upid(1), Some(102), SystemTime::now(), t0);
        assert_eq!(s.tracked.len(), 1);

        // Still running, or one failed status request: nothing ends.
        assert_eq!(
            s.apply_task_status(&upid(1), Ok(status(true, None)), t0),
            None
        );
        assert_eq!(s.apply_task_status(&upid(1), Err(timeout()), t0), None);
        assert!(s.pending.contains(&102) && s.tracked[0].running());
        // An unknown UPID is ignored.
        let ok = || Ok(status(false, Some("OK")));
        assert_eq!(s.apply_task_status(&upid(9), ok(), t0), None);

        let t1 = t0 + secs(3);
        let end = s.apply_task_status(&upid(1), ok(), t1);
        assert_eq!(
            end,
            Some(TaskEnd {
                upid: upid(1),
                vmid: Some(102),
                outcome: TaskOutcome::Ok,
            })
        );
        assert!(s.tracked[0].ok());
        assert!(s.tasks_to_poll().is_empty(), "no polling once ended");
        assert!(
            s.pending.contains(&102),
            "settling until resources are read"
        );
        // A late answer after the end: nothing new.
        assert_eq!(s.apply_task_status(&upid(1), ok(), t1), None);

        // A failure carries its exit status.
        act(&mut s, 103, upid(2), t0);
        let end = s
            .apply_task_status(&upid(2), Ok(status(false, Some("unable to stop"))), t1)
            .unwrap();
        assert_eq!(end.outcome, TaskOutcome::Failed("unable to stop".into()));

        // Old finished tasks are dropped past the limit; running ones stay.
        s.track("pve1", upid(100), None, SystemTime::now(), t0);
        for n in 3..(3 + FINISHED_KEPT as u32 + 5) {
            s.track("pve1", upid(n), None, SystemTime::now(), t0);
            s.apply_task_status(&upid(n), ok(), t1);
        }
        let finished = s.tracked.iter().filter(|t| !t.running()).count();
        assert_eq!(finished, FINISHED_KEPT);
        assert!(s.tracked.iter().any(|t| t.upid == upid(100) && t.running()));
        assert!(!s.tracked.iter().any(|t| t.upid == upid(1)), "oldest gone");
    }

    /// A failed tracked task's log tail is fetched once: queued at its end,
    /// in flight once taken, its answer kept (tail only, on the tracked
    /// task too). An OK end fetches nothing; a failed fetch may be retried.
    #[test]
    fn failed_task_log_is_fetched_once() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        act(&mut s, 102, upid(1), t0);
        act(&mut s, 103, upid(2), t0);
        s.apply_task_status(&upid(1), Ok(status(false, Some("OK"))), t0);
        assert!(s.logs.is_empty(), "an OK end fetches no log");
        assert!(s.take_log_queue().is_empty());

        s.apply_task_status(&upid(2), Ok(status(false, Some("boom"))), t0);
        assert_eq!(s.logs.get(&upid(2).0), Some(&TaskLog::Loading));
        assert!(!s.want_log("pve1", &upid(2)), "already wanted");
        assert_eq!(s.take_log_queue(), vec![("pve1".to_owned(), upid(2))]);
        assert!(s.take_log_queue().is_empty(), "in flight: not asked twice");
        assert!(!s.want_log("pve1", &upid(2)), "loading");

        let lines: Vec<String> = (1..=15).map(|n| format!("line {n}")).collect();
        assert!(s.apply_log(&upid(2), Ok(lines)));
        let tail: Vec<String> = (6..=15).map(|n| format!("line {n}")).collect();
        assert_eq!(s.logs.get(&upid(2).0), Some(&TaskLog::Lines(tail.clone())));
        let tracked = s.tracked.iter().find(|t| t.upid == upid(2)).unwrap();
        assert_eq!(tracked.log_tail, tail);
        assert!(!s.want_log("pve1", &upid(2)), "loaded");
        assert!(!s.apply_log(&upid(2), Ok(Vec::new())), "a stray answer");

        // A cluster task the panel opens: its fetch can fail and be retried.
        let other = Upid("UPID:pve1:1:2:3:vzdump::root@pam:".into());
        s.tasks = vec![TaskSummary {
            upid: other.clone(),
            node: "pve1".into(),
            kind: "vzdump".into(),
            id: None,
            user: "root@pam".into(),
            starttime: 3,
            endtime: Some(4),
            status: Some("bad".into()),
        }];
        assert!(s.want_log("pve1", &other));
        s.take_log_queue();
        assert!(s.apply_log(&other, Err(timeout())));
        assert!(matches!(s.logs.get(&other.0), Some(TaskLog::Failed(_))));
        assert!(s.want_log("pve1", &other), "tried again");

        // Logs of tasks gone from the list and tracking are forgotten.
        let job = Job::Poll(Ok(PollData::Tasks(Vec::new())));
        s.apply_job(PollKind::Tasks, job, SystemTime::now(), t0);
        assert!(!s.logs.contains_key(&other.0));
        assert!(s.logs.contains_key(&upid(2).0), "still tracked");
    }

    /// Warnings are a success: no log is fetched, and `ok()` holds.
    #[test]
    fn warnings_end_as_success_without_a_log() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        act(&mut s, 102, upid(1), t0);
        let end = s
            .apply_task_status(&upid(1), Ok(status(false, Some("WARNINGS: 1"))), t0)
            .unwrap();
        assert_eq!(end.outcome, TaskOutcome::Warnings("WARNINGS: 1".into()));
        assert!(s.tracked[0].ok());
        assert!(s.logs.is_empty() && s.take_log_queue().is_empty());
    }

    /// Pruning a log also drops its queued or in-flight request.
    #[test]
    fn prune_drops_queued_and_in_flight_logs() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        let gone = |n: u32| Upid(format!("UPID:pve1:{n}:2:3:vzdump::root@pam:"));
        assert!(s.want_log("pve1", &gone(1)));
        assert!(s.want_log("pve1", &gone(2)));
        let mut queue = s.take_log_queue();
        let (node, sent) = queue.remove(1);
        s.log_requests.insert(sent.0, (node, Task::ready(())));
        s.log_queue = queue;
        s.prune_logs();
        assert!(s.logs.is_empty());
        assert!(s.log_queue.is_empty());
        assert!(s.log_requests.is_empty());
    }

    /// A reconnect drops log requests in flight (aborting them) and asks
    /// again; an endpoint change forgets every log.
    #[test]
    fn reconnect_requeues_logs_and_endpoint_change_forgets_them() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        act(&mut s, 103, upid(2), t0);
        s.apply_task_status(&upid(2), Ok(status(false, Some("boom"))), t0);
        for (node, upid) in s.take_log_queue() {
            s.log_requests.insert(upid.0, (node, Task::ready(())));
        }
        s.begin_connect(t0);
        assert!(s.log_requests.is_empty());
        assert_eq!(s.take_log_queue(), vec![("pve1".to_owned(), upid(2))]);
        assert_eq!(s.logs.get(&upid(2).0), Some(&TaskLog::Loading));

        s.reset_for_endpoint();
        assert!(s.logs.is_empty() && s.take_log_queue().is_empty());
        assert!(!s.apply_log(&upid(2), Ok(vec!["x".into()])), "dropped");
        assert!(s.logs.is_empty());
    }

    /// A tracked task records when it finished, by this Mac's clock.
    #[test]
    fn tracked_task_records_its_finish() {
        let t0 = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + secs(1000);
        let mut s = ServerState::new(config("a"), t0);
        s.track("pve1", upid(1), None, wall, t0);
        assert_eq!(s.tracked[0].finished, None);
        s.apply_task_status(&upid(1), Ok(status(false, Some("OK"))), t0 + secs(7));
        assert_eq!(s.tracked[0].finished, Some(wall + secs(7)));
    }

    /// A resources request sent at the very instant the task's end was
    /// applied settles its guest: no extra round trip.
    #[test]
    fn settle_counts_an_end_at_the_same_instant() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.clock.opened();
        act(&mut s, 102, upid(1), t0);
        let at = t0 + secs(2);
        s.apply_task_status(&upid(1), Ok(status(false, Some("OK"))), at);
        let out = resources(&mut s, at, at + secs(1));
        assert!(out.changed);
        assert!(s.pending.is_empty());
    }

    /// A reconnect forgets the resources request it dropped, so its
    /// start can't settle a mark later.
    #[test]
    fn begin_connect_forgets_the_resources_start() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.start_kind(PollKind::Resources, t0);
        assert_eq!(s.resources_started, Some(t0));
        s.begin_connect(t0 + secs(1));
        assert_eq!(s.resources_started, None);
    }

    /// A halted server (here: no secret, so no client) still gives up on a
    /// tracked task past its follow time and says so.
    #[test]
    fn halted_tick_still_gives_up_expired_tasks() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(config("a"));
        settings.save(&path).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        cx.update(|cx| {
            cx.subscribe(&servers, move |_, e: &ServersEvent, _| {
                seen.borrow_mut().push(e.clone())
            })
            .detach()
        });
        servers.update(&mut cx, |s, cx| {
            assert!(s.state("a").unwrap().halted());
            s.track_task("a", "pve1", upid(1), Some(102), cx);
        });
        events.borrow_mut().clear();
        servers.update(&mut cx, |s, cx| {
            let later = Instant::now() + PENDING_TIMEOUT + secs(1);
            assert!(s.tick_at("a", later, cx));
            assert_eq!(
                s.state("a").unwrap().tracked[0].outcome,
                TaskOutcome::Unknown
            );
        });
        assert!(events.borrow().contains(&ServersEvent::TaskFinished {
            server: "a".into(),
            upid: upid(1),
            outcome: TaskOutcome::Unknown,
        }));
    }

    /// M1: an ended task's guest stays pending until a resources answer
    /// requested after the end is in.
    #[test]
    fn pending_settles_on_a_later_resources_answer() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.clock.opened();
        act(&mut s, 102, upid(1), t0);

        // A resources request sent before the end, answered after it.
        s.start_kind(PollKind::Resources, t0 + secs(1));
        let end_at = t0 + secs(2);
        s.apply_task_status(&upid(1), Ok(status(false, Some("OK"))), end_at)
            .unwrap();
        let job = Job::Poll(Ok(PollData::Resources(Vec::new())));
        let out = s.apply_job(PollKind::Resources, job, SystemTime::now(), t0 + secs(3));
        assert!(!out.changed);
        assert!(s.pending.contains(&102), "that answer predates the end");
        assert!(
            s.clock.due(PollKind::Resources, t0 + secs(3)),
            "resources asked again at once"
        );

        // One sent after the end clears it.
        let out = resources(&mut s, t0 + secs(4), t0 + secs(5));
        assert!(out.changed, "the row changes");
        assert!(s.pending.is_empty());
        assert!(
            !s.clock.due(PollKind::Resources, t0 + secs(5)),
            "back to the normal interval"
        );

        // A failed resources answer settles nothing; the timeout still
        // bounds it.
        act(&mut s, 103, upid(2), t0);
        s.apply_task_status(&upid(2), Ok(status(false, Some("OK"))), end_at);
        s.start_kind(PollKind::Resources, t0 + secs(6));
        let job = Job::Poll(Err(timeout()));
        s.apply_job(PollKind::Resources, job, SystemTime::now(), t0 + secs(7));
        assert!(s.pending.contains(&103));
        assert!(s.expire_pending(t0 + PENDING_TIMEOUT));
        assert!(s.pending.is_empty());
    }

    /// M2: a task is given up on after MAX_TASK_ERRORS failed requests in a
    /// row, or after PENDING_TIMEOUT; its outcome is then unknown.
    #[test]
    fn tracked_task_is_given_up_with_an_unknown_outcome() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.track("pve1", upid(1), None, SystemTime::now(), t0);
        for _ in 1..MAX_TASK_ERRORS {
            assert_eq!(s.apply_task_status(&upid(1), Err(timeout()), t0), None);
        }
        // A success resets the count.
        s.apply_task_status(&upid(1), Ok(status(true, None)), t0);
        for _ in 1..MAX_TASK_ERRORS {
            assert_eq!(s.apply_task_status(&upid(1), Err(timeout()), t0), None);
        }
        let end = s.apply_task_status(&upid(1), Err(timeout()), t0).unwrap();
        assert_eq!(end.outcome, TaskOutcome::Unknown);
        assert_eq!(s.tracked[0].outcome, TaskOutcome::Unknown);
        assert!(s.tasks_to_poll().is_empty());

        s.track("pve1", upid(2), None, SystemTime::now(), t0);
        assert!(s.expire_tracked(t0 + PENDING_TIMEOUT - secs(1)).is_empty());
        let ends = s.expire_tracked(t0 + PENDING_TIMEOUT);
        assert_eq!(
            ends,
            vec![TaskEnd {
                upid: upid(2),
                vmid: None,
                outcome: TaskOutcome::Unknown,
            }]
        );
        assert!(s.tasks_to_poll().is_empty(), "no more polling");
        assert!(s.expire_tracked(t0 + PENDING_TIMEOUT * 2).is_empty());
        // A status ended without an exit status is unknown too.
        assert_eq!(TaskOutcome::of(&status(false, None)), TaskOutcome::Unknown);
    }

    /// I3: snapshot, rollback, snapshot-delete and QEMU config tasks are
    /// followed (and keep their guest busy) for [`LONG_TASK_TIMEOUT`], not
    /// the power actions' [`PENDING_TIMEOUT`]; a power action keeps 120 s.
    #[test]
    fn long_tasks_are_followed_longer() {
        let long = |kind: &str| {
            Upid(format!(
                "UPID:pve1:00000001:00000000:00000000:{kind}:101:root@pam!xorp:"
            ))
        };
        for kind in [
            "qmsnapshot",
            "vzsnapshot",
            "qmrollback",
            "vzrollback",
            "qmdelsnapshot",
            "vzdelsnapshot",
            "qmconfig",
        ] {
            assert_eq!(follow_window(&long(kind)), LONG_TASK_TIMEOUT, "{kind}");
        }
        for kind in ["qmstart", "qmstop", "vzstart", "qmshutdown", "qmreboot"] {
            assert_eq!(follow_window(&long(kind)), PENDING_TIMEOUT, "{kind}");
        }
        assert_eq!(follow_window(&Upid("garbage".into())), PENDING_TIMEOUT);
        assert!(LONG_TASK_TIMEOUT >= Duration::from_secs(25 * 60));

        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.clock.opened();
        // A snapshot of 101 and a power action on 102, both at t0.
        act(&mut s, 101, long("qmsnapshot"), t0);
        act(&mut s, 102, upid(1), t0);
        let past_power = t0 + PENDING_TIMEOUT;
        assert!(s.expire_pending(past_power), "the power action's mark goes");
        assert_eq!(s.pending, HashSet::from([101]), "the snapshot's stays");
        let ends = s.expire_tracked(past_power);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].upid, upid(1));
        assert!(
            s.tracked
                .iter()
                .any(|t| t.upid == long("qmsnapshot") && t.running()),
            "still followed"
        );

        // Ending for real at 4 minutes: an OK outcome, not given up on.
        let real = t0 + secs(240);
        let end = s
            .apply_task_status(&long("qmsnapshot"), Ok(status(false, Some("OK"))), real)
            .unwrap();
        assert_eq!(end.outcome, TaskOutcome::Ok);

        // One never heard from again is given up on after the long window.
        s.track("pve1", long("vzrollback"), Some(103), SystemTime::now(), t0);
        assert!(
            s.expire_tracked(t0 + LONG_TASK_TIMEOUT - secs(1))
                .is_empty()
        );
        assert_eq!(s.expire_tracked(t0 + LONG_TASK_TIMEOUT).len(), 1);
        act(&mut s, 104, long("qmconfig"), t0);
        assert!(!s.expire_pending(t0 + LONG_TASK_TIMEOUT - secs(1)));
        assert!(s.expire_pending(t0 + LONG_TASK_TIMEOUT));
        assert!(!s.pending.contains(&104));
    }

    /// M3: a mark belongs to its own call's task. After it expires and a
    /// new action starts, the old task's end leaves the new mark alone, and
    /// a late answer to the old call neither owns nor clears it.
    #[test]
    fn pending_belongs_to_its_own_task() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.clock.opened();
        act(&mut s, 102, upid(1), t0);
        assert!(s.expire_pending(t0 + PENDING_TIMEOUT));

        let t1 = t0 + PENDING_TIMEOUT + secs(1);
        act(&mut s, 102, upid(2), t1);
        let ok = || Ok(status(false, Some("OK")));
        s.apply_task_status(&upid(1), ok(), t1 + secs(1)).unwrap();
        resources(&mut s, t1 + secs(2), t1 + secs(3));
        assert!(s.pending.contains(&102), "the old task doesn't own it");

        s.apply_task_status(&upid(2), ok(), t1 + secs(4)).unwrap();
        resources(&mut s, t1 + secs(5), t1 + secs(6));
        assert!(s.pending.is_empty(), "its own task settles it");

        // A late answer to an expired call, after a new one marked it.
        let old = s.mark_pending(103, t0).unwrap();
        s.expire_pending(t0 + PENDING_TIMEOUT);
        let new = s.mark_pending(103, t1).unwrap();
        let late = call(&s, old, 103);
        let out = s.apply_power(&late, Err(timeout()), SystemTime::now(), t1);
        assert!(matches!(out, Some(Err(_))));
        assert!(s.pending.contains(&103), "an old call's error leaves it");
        s.apply_power(&late, Ok(upid(3)), SystemTime::now(), t1);
        s.apply_task_status(&upid(3), ok(), t1 + secs(1));
        resources(&mut s, t1 + secs(2), t1 + secs(3));
        assert!(
            s.pending.contains(&103),
            "an old call's task doesn't own it"
        );
        let current = call(&s, new, 103);
        s.apply_power(&current, Ok(upid(4)), SystemTime::now(), t1);
        s.apply_task_status(&upid(4), ok(), t1 + secs(4));
        resources(&mut s, t1 + secs(5), t1 + secs(6));
        assert!(s.pending.is_empty());
    }

    /// An edit that points the server elsewhere forgets the old endpoint's
    /// pending marks and tasks, and drops a power answer sent before it.
    #[test]
    fn endpoint_change_clears_actions_and_drops_stale_power_answers() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        act(&mut s, 102, upid(1), t0);
        let mark = s.mark_pending(103, t0).unwrap();
        let in_flight = call(&s, mark, 103);

        s.reset_for_endpoint();
        assert!(s.pending.is_empty());
        assert!(s.tracked.is_empty());
        assert!(s.tasks_to_poll().is_empty());

        // The new endpoint's own action on the same VMID.
        let new_mark = s.mark_pending(103, t0).unwrap();
        assert_eq!(
            s.apply_power(&in_flight, Ok(upid(2)), SystemTime::now(), t0),
            None,
            "stale success ignored"
        );
        assert_eq!(
            s.apply_power(&in_flight, Err(timeout()), SystemTime::now(), t0),
            None,
            "stale error ignored"
        );
        assert!(s.tracked.is_empty());
        assert!(s.pending.contains(&103));
        let current = call(&s, new_mark, 103);
        assert!(matches!(
            s.apply_power(&current, Ok(upid(3)), SystemTime::now(), t0),
            Some(Ok(_))
        ));
    }

    /// `Servers::update` with a new host resets the actions; one that keeps
    /// the endpoint (a label edit) keeps them.
    #[test]
    fn update_resets_actions_only_on_an_endpoint_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(config("x"));
        settings.save(&path).unwrap();
        let mut cx = gpui::TestAppContext::single();
        // No secret: it never connects.
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        servers.update(&mut cx, |s, cx| s.mark_pending_for_test("x", 102, cx));

        let mut relabelled = config("x");
        relabelled.label = "Lab 2".into();
        servers.update(&mut cx, |s, cx| s.update(relabelled, None, cx));
        cx.run_until_parked();
        servers.read_with(&cx, |s, _| {
            assert!(s.state("x").unwrap().pending.contains(&102));
        });

        let mut moved = config("x");
        moved.host = "pve2.lan".into();
        servers.update(&mut cx, |s, cx| s.update(moved, None, cx));
        cx.run_until_parked();
        servers.read_with(&cx, |s, _| {
            let state = s.state("x").unwrap();
            assert!(state.pending.is_empty() && state.tracked.is_empty());
            assert_eq!(state.endpoint_gen, 1);
        });
    }

    /// An edit that points the server elsewhere drops the old cluster's
    /// quorum; a label edit keeps it.
    #[test]
    fn update_clears_quorum_on_an_endpoint_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(config("x"));
        settings.save(&path).unwrap();
        let mut cx = gpui::TestAppContext::single();
        // No secret: it never connects.
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        let lost = Quorum {
            nodes: 3,
            quorate: false,
        };
        servers.update(&mut cx, |s, cx| s.set_quorum_for_test("x", Some(lost), cx));
        let quorum = |cx: &mut gpui::TestAppContext| {
            servers.read_with(cx, |s, _| s.state("x").unwrap().quorum)
        };

        let mut relabelled = config("x");
        relabelled.label = "Lab 2".into();
        servers.update(&mut cx, |s, cx| s.update(relabelled, None, cx));
        cx.run_until_parked();
        assert_eq!(quorum(&mut cx), Some(lost));

        let mut moved = config("x");
        moved.host = "pve2.lan".into();
        servers.update(&mut cx, |s, cx| s.update(moved, None, cx));
        cx.run_until_parked();
        assert_eq!(quorum(&mut cx), None);
    }

    /// `answered_since_connect` counts only answers after the last
    /// (re)connect or endpoint change began.
    #[test]
    fn answered_since_connect_resets_on_connect_and_endpoint_change() {
        let mut s = ServerState::new(config("a"), Instant::now());
        let tasks = || Job::Poll(Ok(PollData::Tasks(Vec::new())));
        assert!(!s.answered_since_connect(PollKind::Tasks));
        apply(&mut s, PollKind::Tasks, tasks());
        assert!(s.answered_since_connect(PollKind::Tasks));
        assert!(!s.answered_since_connect(PollKind::Status));

        s.begin_connect(Instant::now());
        assert!(!s.answered_since_connect(PollKind::Tasks));
        apply(&mut s, PollKind::Tasks, tasks());
        assert!(s.answered_since_connect(PollKind::Tasks));

        s.reset_for_endpoint();
        assert!(!s.answered_since_connect(PollKind::Tasks));
        apply(&mut s, PollKind::Tasks, tasks());
        assert!(s.answered_since_connect(PollKind::Tasks));
        assert_eq!(s.answered(PollKind::Tasks), 3, "never reset");
    }

    #[test]
    fn node_override_is_saved_and_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        // A server that never connects: no secret.
        settings.upsert_server(config("x"));
        settings.save(&path).unwrap();
        let mut cx = gpui::TestAppContext::single();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        cx.run_until_parked();
        let at = |cx: &mut gpui::TestAppContext| {
            servers.read_with(cx, |s, _| s.ssh_address("x", "pve2"))
        };
        assert_eq!(at(&mut cx), None);
        servers.update(&mut cx, |s, cx| {
            s.set_nodes_for_test("x", vec![node("pve2", Some("10.0.0.2"), false)], cx)
        });
        assert_eq!(at(&mut cx).as_deref(), Some("10.0.0.2"));

        servers.update(&mut cx, |s, cx| {
            s.set_node_override("x", "pve2", Some(" pve2.lan "), cx)
        });
        assert_eq!(at(&mut cx).as_deref(), Some("pve2.lan"));
        let saved = Settings::load(&path).unwrap();
        assert_eq!(saved.servers[0].node_overrides["pve2"], "pve2.lan");

        // Blank clears it: back to the cluster IP.
        servers.update(&mut cx, |s, cx| {
            s.set_node_override("x", "pve2", Some("  "), cx)
        });
        assert_eq!(at(&mut cx).as_deref(), Some("10.0.0.2"));
        assert!(
            Settings::load(&path).unwrap().servers[0]
                .node_overrides
                .is_empty()
        );
        assert_eq!(
            servers.read_with(&cx, |s, _| s.ssh_address("gone", "pve2")),
            None
        );
    }

    #[test]
    fn empty_guest_settings_removed() {
        let (_dir, path, servers) = {
            let mut cx = gpui::TestAppContext::single();
            let r = offline(config("x"), &mut cx);
            (r.0, r.1, (r.2, cx))
        };
        let (servers, mut cx) = servers;
        let seen = events(&servers, &mut cx);
        let gen_before = servers.read_with(&cx, |s, _| s.state("x").unwrap().endpoint_gen);
        let set = |cx: &mut gpui::TestAppContext, g: GuestSettings| {
            servers.update(cx, |s, cx| s.set_guest_settings("x", 101, g, cx));
        };
        set(
            &mut cx,
            GuestSettings {
                user: Some("ubuntu".into()),
                address: Some("10.0.0.9:2222".into()),
            },
        );
        let saved = Settings::load(&path).unwrap();
        assert_eq!(saved.servers[0].guest_user(101), "ubuntu");
        assert_eq!(
            saved.servers[0].guests[&101].address.as_deref(),
            Some("10.0.0.9:2222")
        );
        assert!(seen.borrow().contains(&ServersEvent::Changed("x".into())));
        // Settings alone never reconnect.
        let gen_after = servers.read_with(&cx, |s, _| s.state("x").unwrap().endpoint_gen);
        assert_eq!(gen_before, gen_after);

        // Blank strings count as unset; an empty entry is removed.
        set(
            &mut cx,
            GuestSettings {
                user: Some("  ".into()),
                address: None,
            },
        );
        assert!(Settings::load(&path).unwrap().servers[0].guests.is_empty());
        servers.read_with(&cx, |s, _| {
            assert!(s.state("x").unwrap().config.guests.is_empty())
        });
    }

    fn fp(byte: u8) -> Fingerprint {
        vec![format!("{byte:02X}"); 32].join(":").parse().unwrap()
    }

    /// A settings file holding `config` and a `Servers` over it with no
    /// secret, so it never connects.
    fn offline(
        config: ServerConfig,
        cx: &mut gpui::TestAppContext,
    ) -> (tempfile::TempDir, PathBuf, gpui::Entity<Servers>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(config);
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), store, cx));
        cx.run_until_parked();
        (dir, path, servers)
    }

    fn events(
        servers: &gpui::Entity<Servers>,
        cx: &mut gpui::TestAppContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<ServersEvent>>> {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(servers, move |_, e: &ServersEvent, _| {
                sink.borrow_mut().push(e.clone())
            })
            .detach()
        });
        seen
    }

    #[test]
    fn trust_presented_pins_and_clears_system() {
        let mut c = config("x");
        c.record_trust(fp(0x11), true);
        assert_eq!(c.trust(), CertTrust::System { last: fp(0x11) });
        let mut cx = gpui::TestAppContext::single();
        let (_dir, path, servers) = offline(c, &mut cx);
        servers.update(&mut cx, |s, cx| {
            s.set_cert_problem_for_test(
                "x",
                CertProblem::Mismatch {
                    expected: fp(0x11),
                    presented: fp(0x22),
                },
                cx,
            )
        });

        servers.update(&mut cx, |s, cx| s.trust_presented("x", fp(0x22), cx));
        cx.run_until_parked();
        servers.read_with(&cx, |s, _| {
            let state = s.state("x").unwrap();
            assert_eq!(state.config.trust(), CertTrust::Pinned(fp(0x22)));
            assert!(!state.config.cert_system_trusted);
            assert_eq!(state.cert_problem, None, "polling restarts");
        });
        let saved = &Settings::load(&path).unwrap().servers[0];
        assert_eq!(saved.cert_sha256, Some(fp(0x22).to_string()));
        assert!(!saved.cert_system_trusted);
    }

    /// The edit chain with the secret left blank: the form gives no secret,
    /// `update` passes none on, and the connect reads the stored one back
    /// without writing over it.
    #[test]
    fn edit_keeps_secret_when_blank() {
        let secrets = MemorySecrets::new();
        secrets.set("x", &Secret::new("kept")).unwrap();
        let mut edited = config("x");
        edited.label = "Renamed".into();
        assert!(build_client(&edited, &secrets, None).is_ok());
        assert_eq!(secrets.get("x").unwrap().unwrap().expose(), "kept");

        let mut cx = gpui::TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        // A port nothing listens on, on this machine: never a real host.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut c = config("x");
        c.host = "127.0.0.1".into();
        c.port = port;
        settings.upsert_server(c.clone());
        settings.save(&path).unwrap();
        let store = Arc::new(MemorySecrets::new());
        store.set("x", &Secret::new("kept")).unwrap();
        let dyn_store: Arc<dyn SecretStore> = store.clone();
        let servers = cx.new(|cx| Servers::new(Some(path.clone()), dyn_store, cx));
        cx.run_until_parked();
        c.label = "Renamed".into();
        servers.update(&mut cx, |s, cx| s.update(c.clone(), None, cx));
        cx.run_until_parked();
        assert_eq!(store.get("x").unwrap().unwrap().expose(), "kept");
        assert_eq!(Settings::load(&path).unwrap().servers[0].label, "Renamed");
        servers.update(&mut cx, |s, cx| {
            s.update(c.clone(), Some(Secret::new("new")), cx)
        });
        cx.run_until_parked();
        assert_eq!(store.get("x").unwrap().unwrap().expose(), "new");
        // Stop its poll loop before the test ends.
        servers.update(&mut cx, |s, cx| s.remove("x", cx));
        cx.run_until_parked();
    }

    /// Trust new certificate… is offered for a changed certificate only:
    /// an untrusted one on an added server never is (downgrade protection
    /// turns a system-trusted server's untrusted certificate into a
    /// mismatch upstream).
    #[test]
    fn retrust_offered_only_on_mismatch() {
        let mismatch = CertProblem::Mismatch {
            expected: fp(0x11),
            presented: fp(0x22),
        };
        assert_eq!(retrust_offer(Some(&mismatch)), Some((fp(0x11), fp(0x22))));
        let untrusted = CertProblem::Untrusted {
            presented: fp(0x22),
        };
        assert_eq!(retrust_offer(Some(&untrusted)), None);
        assert_eq!(retrust_offer(None), None);
    }

    /// The pin is the fingerprint shown, and only after a probe pinned to it
    /// succeeded.
    #[test]
    fn retrust_pins_exactly_the_shown_fingerprint() {
        let pinned = |presented| ObservedTrust {
            presented,
            problem: None,
            accepted_by_system: false,
        };
        assert_eq!(
            retrust_pin(fp(0x22), Ok(pinned(Some(fp(0x22))))),
            Ok(fp(0x22))
        );
        // A probe that recorded no certificate confirms nothing.
        let none = retrust_pin(fp(0x22), Ok(pinned(None))).unwrap_err();
        assert!(none.starts_with("Nothing was trusted: "), "{none}");
        // Never another certificate than the one shown.
        let other = retrust_pin(fp(0x22), Ok(pinned(Some(fp(0x33))))).unwrap_err();
        assert!(other.starts_with("Nothing was trusted: "), "{other}");
        // A failed probe pins nothing and says why.
        let e = ApiError::Cert {
            host: "pve.lan".into(),
            problem: CertProblem::Mismatch {
                expected: fp(0x22),
                presented: fp(0x33),
            },
        };
        assert_eq!(
            retrust_pin(fp(0x22), Err(e.message())),
            Err(format!("Nothing was trusted: {}", e.message()))
        );
    }

    /// A re-trust answer is dropped once the server is gone or points
    /// elsewhere; a label edit meanwhile doesn't matter.
    #[test]
    fn retrust_applies_only_to_the_same_endpoint() {
        let sent = config("x").endpoint();
        assert!(retrust_applies(Some(&config("x")), &sent));
        let mut relabelled = config("x");
        relabelled.label = "Other".into();
        assert!(retrust_applies(Some(&relabelled), &sent));
        for change in [
            |c: &mut ServerConfig| c.host = "pve2.lan".into(),
            |c: &mut ServerConfig| c.port = 8007,
            |c: &mut ServerConfig| c.token_id = "root@pam!other".into(),
        ] {
            let mut moved = config("x");
            change(&mut moved);
            assert!(!retrust_applies(Some(&moved), &sent));
        }
        assert!(!retrust_applies(None, &sent), "removed");
    }

    /// A relabel saves without reconnecting; a new secret, endpoint or
    /// trust reconnects.
    #[test]
    fn relabel_does_not_reconnect() {
        let mut cx = gpui::TestAppContext::single();
        let (_dir, path, servers) = offline(config("x"), &mut cx);
        let connect_gen = |cx: &mut gpui::TestAppContext| {
            servers.read_with(cx, |s, _| s.state("x").unwrap().connect_gen)
        };
        let before = connect_gen(&mut cx);
        let mut relabelled = config("x");
        relabelled.label = "Lab 2".into();
        servers.update(&mut cx, |s, cx| s.update(relabelled.clone(), None, cx));
        cx.run_until_parked();
        assert_eq!(connect_gen(&mut cx), before, "no reconnect");
        assert_eq!(Settings::load(&path).unwrap().servers[0].label, "Lab 2");
        assert_eq!(
            servers.read_with(&cx, |s, _| s.state("x").unwrap().config.label.clone()),
            "Lab 2"
        );

        assert!(!needs_reconnect(&config("x"), &relabelled, false));
        assert!(needs_reconnect(&config("x"), &relabelled, true), "a secret");
        let mut pinned = relabelled.clone();
        pinned.record_trust(fp(0x11), false);
        assert!(needs_reconnect(&config("x"), &pinned, false), "trust");
        let mut token = relabelled.clone();
        token.token_id = "root@pam!other".into();
        assert!(needs_reconnect(&config("x"), &token, false), "token");
        let mut moved = relabelled;
        moved.host = "pve2.lan".into();
        assert!(needs_reconnect(&config("x"), &moved, false), "host");
        servers.update(&mut cx, |s, cx| s.update(moved, None, cx));
        cx.run_until_parked();
        assert_eq!(connect_gen(&mut cx), before + 1);
    }

    /// A store that records the order of its calls; `set` is slow.
    struct Recording {
        inner: MemorySecrets,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl SecretStore for Recording {
        fn get(&self, account: &str) -> Result<Option<Secret>, SecretError> {
            self.calls.lock().unwrap().push(format!("get {account}"));
            self.inner.get(account)
        }
        fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError> {
            std::thread::sleep(Duration::from_millis(100));
            self.calls.lock().unwrap().push(format!("set {account}"));
            self.inner.set(account, secret)
        }
        fn delete(&self, account: &str) -> Result<(), SecretError> {
            self.calls.lock().unwrap().push(format!("delete {account}"));
            self.inner.delete(account)
        }
    }

    /// Remove's delete runs after a write still in progress for the same
    /// account, so no secret is left behind.
    #[test]
    fn remove_deletes_after_an_earlier_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut settings = Settings::default();
        settings.upsert_server(config("x"));
        settings.save(&path).unwrap();
        let store = Arc::new(Recording {
            inner: MemorySecrets::new(),
            calls: Default::default(),
        });
        let dyn_store: Arc<dyn SecretStore> = store.clone();
        let mut cx = gpui::TestAppContext::single();
        let servers = cx.new(|cx| Servers::new(Some(path), dyn_store, cx));
        cx.run_until_parked();
        // A bad host: the client is never built, so nothing connects.
        let mut c = config("x");
        c.host = "bad host/name".into();
        servers.update(&mut cx, |s, cx| {
            s.update(c, Some(Secret::new("s3cret")), cx);
            s.remove("x", cx);
        });
        cx.run_until_parked();
        let calls = store.calls.lock().unwrap().clone();
        let set = calls.iter().position(|c| c == "set x").expect("set ran");
        let delete = calls
            .iter()
            .position(|c| c == "delete x")
            .expect("delete ran");
        assert!(set < delete, "{calls:?}");
        assert!(
            store.inner.get("x").unwrap().is_none(),
            "nothing left behind"
        );
    }

    /// Removing a server, or pointing it elsewhere, tells the workspace
    /// its actions are gone (start waits are purged on it); a label edit
    /// doesn't.
    #[test]
    fn remove_and_endpoint_change_emit_reset() {
        let mut cx = gpui::TestAppContext::single();
        let (_dir, _path, servers) = offline(config("x"), &mut cx);
        let seen = events(&servers, &mut cx);
        let resets = |seen: &std::cell::RefCell<Vec<ServersEvent>>| {
            seen.borrow()
                .iter()
                .filter(|e| matches!(e, ServersEvent::Reset(id) if id == "x"))
                .count()
        };
        let mut relabelled = config("x");
        relabelled.label = "Lab 2".into();
        servers.update(&mut cx, |s, cx| s.update(relabelled, None, cx));
        cx.run_until_parked();
        assert_eq!(resets(&seen), 0);
        let mut moved = config("x");
        moved.port = 8007;
        servers.update(&mut cx, |s, cx| s.update(moved, None, cx));
        cx.run_until_parked();
        assert_eq!(resets(&seen), 1);
        servers.update(&mut cx, |s, cx| s.remove("x", cx));
        cx.run_until_parked();
        assert_eq!(resets(&seen), 2);
    }

    /// `Servers::power` end to end against a local port that refuses: the
    /// guest is pending while the call is out and a second action is
    /// refused; the refusal clears the mark and emits `ActionFailed`.
    #[test]
    fn power_marks_pending_refuses_a_second_and_reports_a_failure() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let mut c = config("x");
        c.host = "127.0.0.1".into();
        c.port = port;
        let mut cx = gpui::TestAppContext::single();
        let (_dir, _path, servers) = offline(c, &mut cx);
        let seen = events(&servers, &mut cx);
        let guest = Resource::Guest {
            kind: proxmox_api::GuestKind::Lxc,
            vmid: 102,
            node: "pve1".into(),
            name: Some("db".into()),
            status: "stopped".into(),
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
        servers.update(&mut cx, |s, cx| {
            assert_eq!(
                s.power("x", 102, PowerAction::Start, cx),
                Err("Not connected to Lab.".to_owned())
            );
            s.set_client_for_test("x", cx);
            s.set_resources_for_test("x", vec![guest], cx);
            assert_eq!(
                s.power("x", 999, PowerAction::Start, cx),
                Err("999 is no longer on Lab.".to_owned())
            );
            assert_eq!(s.power("x", 102, PowerAction::Start, cx), Ok(()));
            assert!(s.state("x").unwrap().pending.contains(&102));
            assert_eq!(
                s.power("x", 102, PowerAction::Stop, cx),
                Err("An action on 102 is still running.".to_owned())
            );
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let failed = seen.borrow().iter().any(|e| {
                matches!(e, ServersEvent::ActionFailed { server, vmid: 102, .. } if server == "x")
            });
            if failed {
                break;
            }
            assert!(Instant::now() < deadline, "the refusal never came back");
            std::thread::sleep(Duration::from_millis(20));
        }
        servers.read_with(&cx, |s, _| {
            let state = s.state("x").unwrap();
            assert!(state.pending.is_empty());
            assert!(state.power_requests.is_empty());
        });
    }

    /// A probe that records a renewed certificate while `/cluster/status`
    /// is refused in the same answer: the trust reconnects, which clears
    /// the problem, so no `CertProblem` is told.
    #[test]
    fn a_recorded_trust_drops_the_same_answers_cert_problem() {
        let mut cx = gpui::TestAppContext::single();
        let (_dir, _path, servers) = offline(config("x"), &mut cx);
        let seen = events(&servers, &mut cx);
        let problem = CertProblem::Untrusted {
            presented: fp(0x22),
        };
        servers.update(&mut cx, |s, cx| {
            let connect_gen = s.state("x").unwrap().connect_gen;
            s.state_mut("x")
                .unwrap()
                .start_kind(PollKind::Status, Instant::now());
            let job = Job::Status(Ok((system(fp(0x11)), Err(cert(&problem)))));
            s.on_job("x", connect_gen, PollKind::Status, job, cx);
        });
        cx.run_until_parked();
        let seen = seen.borrow();
        assert!(
            !seen
                .iter()
                .any(|e| matches!(e, ServersEvent::CertProblem(..))),
            "{seen:?}"
        );
        assert!(seen.contains(&ServersEvent::Changed("x".into())));
        servers.read_with(&cx, |s, _| {
            assert_eq!(
                s.state("x").unwrap().config.trust(),
                CertTrust::System { last: fp(0x11) }
            );
        });
    }
}
