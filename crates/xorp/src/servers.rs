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
    ApiClient, ApiError, ClusterNode, Endpoint, PowerAction, Resource, Secret, SecretError,
    SecretStore, TaskStatus, TaskSummary, Upid, Version,
};

use crate::poll::{PollClock, PollKind};
use crate::runtime;
use crate::settings::{ServerConfig, Settings};

/// How often each server's poll loop asks its clock what is due. Also how
/// often a tracked task's status is asked for.
const TICK: Duration = Duration::from_secs(1);
/// How long a guest stays pending if its task never reports an end (lost
/// task, unreachable server), so it is never locked for good.
pub const PENDING_TIMEOUT: Duration = Duration::from_secs(120);
/// How many finished tracked tasks a server keeps for the tasks panel.
pub const FINISHED_KEPT: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServersEvent {
    /// Something shown for this server changed (data, error, staleness,
    /// connecting), or it was added, edited or removed.
    Changed(String),
    /// The server's certificate was refused; it stops polling until it is
    /// trusted ([`Servers::trust_presented`]) or edited.
    CertProblem(String, CertProblem),
    /// A power action on server `server` failed before it became a task;
    /// `message` is the error's UI text.
    ActionFailed { server: String, message: String },
    /// A tracked task ended (its guest is no longer pending).
    TaskFinished {
        server: String,
        upid: Upid,
        ok: bool,
        exitstatus: Option<String>,
    },
}

/// A task Xorp started and follows (`/nodes/{node}/tasks/{upid}/status`,
/// every second until it ends). Not persisted.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedTask {
    pub server: String,
    pub node: String,
    pub upid: Upid,
    /// The guest it was started for, pending until it ends.
    pub vmid: Option<u32>,
    pub started: SystemTime,
    pub status: TaskStatus,
    /// Filled by Task 9 on failure.
    pub log_tail: Vec<String>,
}

impl TrackedTask {
    pub fn running(&self) -> bool {
        self.status.running
    }

    /// Ended with exit status `OK`.
    pub fn ok(&self) -> bool {
        !self.status.running && self.status.exitstatus.as_deref() == Some("OK")
    }
}

/// A tracked task's end, from [`ServerState::apply_task_status`].
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEnd {
    pub upid: Upid,
    pub vmid: Option<u32>,
    pub ok: bool,
    pub exitstatus: Option<String>,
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
    Status(Vec<ClusterNode>),
    Tasks(Vec<TaskSummary>),
}

/// One finished poll job.
#[derive(Debug)]
pub enum Job {
    /// `Resources` or `Tasks`: a plain request. Never carries trust.
    Poll(Result<PollData, ApiError>),
    /// `Status`: the probe, and only if it succeeded, its handshake record
    /// and `/cluster/status`'s result.
    Status(Result<(ObservedTrust, Result<Vec<ClusterNode>, ApiError>), ApiError>),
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
    pub tasks: Vec<TaskSummary>,
    /// When a poll last succeeded. Not a `Changed` trigger on its own.
    pub last_ok: Option<SystemTime>,
    /// Some poll kind is failing, so the data shown may be out of date.
    pub stale: bool,
    pub cert_problem: Option<CertProblem>,
    /// VMIDs with a power action in flight: from the call until its task
    /// ends, the call fails, or [`PENDING_TIMEOUT`].
    pub pending: HashSet<u32>,
    /// When each pending VMID stops being pending regardless.
    pending_until: HashMap<u32, Instant>,
    /// Tasks Xorp started here, running first then finished, oldest first.
    pub tracked: Vec<TrackedTask>,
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
    /// Power calls in flight, by VMID. Kept through a reconnect: dropping
    /// one would abort a POST that may already have acted.
    power_requests: HashMap<u32, Task<()>>,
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
            tasks: Vec::new(),
            last_ok: None,
            stale: false,
            cert_problem: None,
            pending: HashSet::new(),
            pending_until: HashMap::new(),
            tracked: Vec::new(),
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

    /// Starts a (re)connect: drops the client and in-flight requests, shuts
    /// the clock until the next successful probe and clears errors. Returns
    /// the generation the connect's result must carry.
    fn begin_connect(&mut self, now: Instant) -> u64 {
        self.connect_gen += 1;
        self.connecting = true;
        self.requests.clear();
        self.task_requests.clear();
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

    /// Marks `vmid` pending until `now + PENDING_TIMEOUT` at the latest.
    /// `false` (and nothing changes) if it already was.
    pub fn mark_pending(&mut self, vmid: u32, now: Instant) -> bool {
        if !self.pending.insert(vmid) {
            return false;
        }
        self.pending_until.insert(vmid, now + PENDING_TIMEOUT);
        true
    }

    /// Whether `vmid` was pending.
    pub fn clear_pending(&mut self, vmid: u32) -> bool {
        self.pending_until.remove(&vmid);
        self.pending.remove(&vmid)
    }

    /// Clears every VMID pending past its timeout; whether any was.
    pub fn expire_pending(&mut self, now: Instant) -> bool {
        let expired: Vec<u32> = self
            .pending_until
            .iter()
            .filter(|&(_, &until)| now >= until)
            .map(|(&vmid, _)| vmid)
            .collect();
        for vmid in &expired {
            self.clear_pending(*vmid);
        }
        !expired.is_empty()
    }

    /// Follows `upid` (once; a repeat is ignored) until it ends.
    pub fn track(&mut self, node: &str, upid: Upid, vmid: Option<u32>, wall: SystemTime) {
        if self.tracked.iter().any(|t| t.upid == upid) {
            return;
        }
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
            log_tail: Vec::new(),
        });
    }

    /// The running tracked tasks with no status request in flight.
    fn tasks_to_poll(&self) -> Vec<(String, Upid)> {
        self.tracked
            .iter()
            .filter(|t| t.running() && !self.task_requests.contains_key(&t.upid.0))
            .map(|t| (t.node.clone(), t.upid.clone()))
            .collect()
    }

    /// Takes a tracked task's status answer. An error changes nothing (it
    /// is asked again next second; the pending timeout bounds the wait).
    /// When it ended: its guest stops pending, finished tasks beyond
    /// [`FINISHED_KEPT`] are dropped, and the end is returned.
    pub fn apply_task_status(
        &mut self,
        upid: &Upid,
        result: Result<TaskStatus, ApiError>,
    ) -> Option<TaskEnd> {
        let status = result.ok()?;
        let task = self
            .tracked
            .iter_mut()
            .find(|t| t.upid == *upid && t.running())?;
        task.status = status;
        if task.running() {
            return None;
        }
        let end = TaskEnd {
            upid: upid.clone(),
            vmid: task.vmid,
            ok: task.ok(),
            exitstatus: task.status.exitstatus.clone(),
        };
        if let Some(vmid) = end.vmid {
            self.clear_pending(vmid);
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
        Some(end)
    }

    /// Takes a power call's answer for `vmid` on `node`: a UPID is tracked;
    /// an error clears the pending mark and gives the text to show.
    pub fn apply_power(
        &mut self,
        node: &str,
        vmid: u32,
        result: Result<Upid, ApiError>,
        wall: SystemTime,
    ) -> Result<Upid, String> {
        match result {
            Ok(upid) => {
                self.track(node, upid.clone(), Some(vmid), wall);
                Ok(upid)
            }
            Err(e) => {
                self.clear_pending(vmid);
                Err(e.message())
            }
        }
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
                outcome.changed = match data {
                    PollData::Resources(v) => replace(&mut self.resources, v),
                    PollData::Status(v) => replace(&mut self.nodes, v),
                    PollData::Tasks(v) => replace(&mut self.tasks, v),
                };
                self.kind_errors.remove(&kind);
                self.last_ok = Some(wall);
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

/// The SSH address for `node` of a server: the override, else the server's
/// own host for the node it is (`local`), else the node's cluster IP.
pub fn ssh_address(config: &ServerConfig, nodes: &[ClusterNode], node: &str) -> Option<String> {
    if let Some(host) = config.node_overrides.get(node) {
        return Some(host.clone());
    }
    let entry = nodes.iter().find(|n| n.name == node)?;
    if entry.local {
        Some(config.host.clone())
    } else {
        entry.ip.clone()
    }
}

/// The registry of configured servers. Created once at app start.
pub struct Servers {
    servers: Vec<ServerState>,
    settings_path: Option<PathBuf>,
    secrets: Arc<dyn SecretStore>,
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
        };
        for config in configs {
            servers.insert(config, None, cx);
        }
        servers
    }

    pub fn state(&self, id: &str) -> Option<&ServerState> {
        self.servers.iter().find(|s| s.config.id == id)
    }

    /// In settings order.
    pub fn iter(&self) -> impl Iterator<Item = &ServerState> {
        self.servers.iter()
    }

    /// Where the secrets live. Blocking: read it off the UI thread.
    pub fn secrets(&self) -> Arc<dyn SecretStore> {
        self.secrets.clone()
    }

    pub fn ssh_address(&self, server_id: &str, node: &str) -> Option<String> {
        let state = self.state(server_id)?;
        ssh_address(&state.config, &state.nodes, node)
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

    /// Replaces a server's config (and its secret, if given), saves, and
    /// reconnects. Resumes polling after a certificate problem.
    pub fn update(&mut self, config: ServerConfig, secret: Option<Secret>, cx: &mut Context<Self>) {
        let id = config.id.clone();
        let Some(state) = self.state_mut(&id) else {
            return;
        };
        if state.config.endpoint() != config.endpoint() {
            // Another server, perhaps: don't show the old one's data.
            state.resources.clear();
            state.nodes.clear();
            state.tasks.clear();
            state.last_ok = None;
        }
        state.config = config.clone();
        self.save_settings(|s| s.upsert_server(config));
        self.connect(&id, secret, cx);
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
        let secrets = self.secrets.clone();
        let account = id.to_owned();
        cx.background_spawn(async move {
            if let Err(e) = secrets.delete(&account) {
                eprintln!("xorp: could not delete the API token from Keychain: {e}");
            }
        })
        .detach();
        self.save_settings(|s| {
            s.remove_server(id);
        });
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// The user trusts the certificate `fp`: pin it, save, and reconnect.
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
        if !state.mark_pending(vmid, Instant::now()) {
            return Err(format!("An action on {vmid} is still running."));
        }
        let host = client.host().to_owned();
        let call_node = node.clone();
        let work = on_tokio(async move { client.power(&call_node, kind, vmid, action).await });
        let id = id.to_owned();
        let task_id = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = work.await.unwrap_or_else(|| Err(task_stopped(host)));
            let _ = this.update(cx, |servers, cx| {
                servers.on_power(&task_id, &node, vmid, result, cx)
            });
        });
        state.power_requests.insert(vmid, task);
        cx.emit(ServersEvent::Changed(id.clone()));
        cx.notify();
        Ok(())
    }

    fn on_power(
        &mut self,
        id: &str,
        node: &str,
        vmid: u32,
        result: Result<Upid, ApiError>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.state_mut(id) else {
            return;
        };
        state.power_requests.remove(&vmid);
        match state.apply_power(node, vmid, result, SystemTime::now()) {
            Ok(_) => {
                // The task's status is asked for on the next ticks.
                self.poll_now(id, PollKind::Resources, cx);
            }
            Err(message) => cx.emit(ServersEvent::ActionFailed {
                server: id.to_owned(),
                message,
            }),
        }
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// Follows task `upid` on `node` of server `id` (status every second
    /// until it ends); `origin_vmid` stays pending until then.
    pub fn track_task(
        &mut self,
        id: &str,
        node: &str,
        upid: Upid,
        origin_vmid: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.state_mut(id) {
            state.track(node, upid, origin_vmid, SystemTime::now());
            self.tick(id, cx);
            cx.emit(ServersEvent::Changed(id.to_owned()));
            cx.notify();
        }
    }

    fn state_mut(&mut self, id: &str) -> Option<&mut ServerState> {
        self.servers.iter_mut().find(|s| s.config.id == id)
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
        let secrets = self.secrets.clone();
        let Some(state) = self.state_mut(id) else {
            return;
        };
        let connect_gen = state.begin_connect(Instant::now());
        let config = state.config.clone();
        let job =
            cx.background_spawn(async move { build_client(&config, secrets.as_ref(), secret) });
        let id = id.to_owned();
        state.connect_task = Some(cx.spawn(async move |this, cx| {
            let result = job.await;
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
        }));
    }

    /// Starts every due request of server `id`. `false` once the server is
    /// gone, which ends its loop.
    fn tick(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.state_mut(id) else {
            return false;
        };
        let now = Instant::now();
        if state.expire_pending(now) {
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
            state.clock.started(kind, now);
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
        true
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
        if let Some(end) = state.apply_task_status(upid, result) {
            cx.emit(ServersEvent::TaskFinished {
                server: id.to_owned(),
                upid: end.upid,
                ok: end.ok,
                exitstatus: end.exitstatus,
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
        if let Some(problem) = outcome.cert_problem {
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

fn task_stopped(host: String) -> ApiError {
    ApiError::Connect {
        host,
        detail: "the request task stopped".into(),
    }
}

/// Runs `work` on the tokio runtime. The returned future (awaited from a
/// GPUI task) yields its output, or `None` if it panicked; dropping it
/// aborts the work.
fn on_tokio<T: Send + 'static>(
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
        state.clock.started(kind, Instant::now());
        state.apply_job(kind, job, SystemTime::now(), Instant::now())
    }

    fn ok_status(observed: ObservedTrust, nodes: Vec<ClusterNode>) -> Job {
        Job::Status(Ok((observed, Ok(nodes))))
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

    #[test]
    fn pending_set_clear_and_timeout() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        assert!(s.mark_pending(102, t0));
        assert!(!s.mark_pending(102, t0), "already pending");
        assert!(s.pending.contains(&102));
        assert!(s.clear_pending(102));
        assert!(!s.clear_pending(102));
        assert!(s.pending.is_empty());

        assert!(s.mark_pending(102, t0));
        assert!(s.mark_pending(103, t0 + Duration::from_secs(60)));
        assert!(!s.expire_pending(t0 + PENDING_TIMEOUT - Duration::from_millis(1)));
        assert_eq!(s.pending, HashSet::from([102, 103]));
        assert!(s.expire_pending(t0 + PENDING_TIMEOUT), "102 timed out");
        assert_eq!(s.pending, HashSet::from([103]));
        assert!(!s.expire_pending(t0 + PENDING_TIMEOUT));
        assert!(s.expire_pending(t0 + PENDING_TIMEOUT + Duration::from_secs(60)));
        assert!(s.pending.is_empty());

        // Cleared then marked again: a fresh timeout.
        assert!(s.mark_pending(102, t0));
        s.clear_pending(102);
        let t1 = t0 + Duration::from_secs(100);
        assert!(s.mark_pending(102, t1));
        assert!(!s.expire_pending(t0 + PENDING_TIMEOUT));
        assert!(s.pending.contains(&102));
    }

    #[test]
    fn power_error_clears_pending_with_its_message() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.mark_pending(102, t0);
        let forbidden = ApiError::Forbidden {
            host: "pve.lan".into(),
            reason: "Permission check failed (/vms/102, VM.PowerMgmt)".into(),
        };
        let out = s.apply_power("pve1", 102, Err(forbidden), SystemTime::now());
        assert_eq!(
            out,
            Err("The API token can't do that on pve.lan: \
                 Permission check failed (/vms/102, VM.PowerMgmt)"
                .into())
        );
        assert!(s.pending.is_empty());
        assert!(s.tracked.is_empty());
    }

    #[test]
    fn tracked_task_lifecycle() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        s.mark_pending(102, t0);
        let out = s.apply_power("pve1", 102, Ok(upid(1)), SystemTime::now());
        assert_eq!(out, Ok(upid(1)));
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
        s.track("pve1", upid(1), Some(102), SystemTime::now());
        assert_eq!(s.tracked.len(), 1);

        // Still running, or a failed status request: nothing ends.
        assert_eq!(s.apply_task_status(&upid(1), Ok(status(true, None))), None);
        assert_eq!(s.apply_task_status(&upid(1), Err(timeout())), None);
        assert!(s.pending.contains(&102) && s.tracked[0].running());
        // An unknown UPID is ignored.
        assert_eq!(
            s.apply_task_status(&upid(9), Ok(status(false, Some("OK")))),
            None
        );

        let end = s.apply_task_status(&upid(1), Ok(status(false, Some("OK"))));
        assert_eq!(
            end,
            Some(TaskEnd {
                upid: upid(1),
                vmid: Some(102),
                ok: true,
                exitstatus: Some("OK".into()),
            })
        );
        assert!(s.pending.is_empty(), "the end clears pending");
        assert!(s.tracked[0].ok());
        assert!(s.tasks_to_poll().is_empty(), "no polling once ended");
        // A late answer after the end: nothing new.
        assert_eq!(
            s.apply_task_status(&upid(1), Ok(status(false, Some("OK")))),
            None
        );

        // A failure carries its exit status.
        s.mark_pending(103, t0);
        s.track("pve1", upid(2), Some(103), SystemTime::now());
        let end = s
            .apply_task_status(&upid(2), Ok(status(false, Some("unable to stop"))))
            .unwrap();
        assert!(!end.ok);
        assert_eq!(end.exitstatus.as_deref(), Some("unable to stop"));
        assert!(s.pending.is_empty());

        // Old finished tasks are dropped past the limit; running ones stay.
        s.track("pve1", upid(100), None, SystemTime::now());
        for n in 3..(3 + FINISHED_KEPT as u32 + 5) {
            s.track("pve1", upid(n), None, SystemTime::now());
            s.apply_task_status(&upid(n), Ok(status(false, Some("OK"))));
        }
        let finished = s.tracked.iter().filter(|t| !t.running()).count();
        assert_eq!(finished, FINISHED_KEPT);
        assert!(s.tracked.iter().any(|t| t.upid == upid(100) && t.running()));
        assert!(!s.tracked.iter().any(|t| t.upid == upid(1)), "oldest gone");
    }

    #[test]
    fn ssh_address_picks_override_local_then_ip() {
        let mut c = config("a");
        c.host = "100.64.0.1".into();
        c.node_overrides.insert("pve3".into(), "pve3.lan".into());
        let nodes = vec![
            node("pve1", Some("10.0.0.1"), true),
            node("pve2", Some("10.0.0.2"), false),
            node("pve3", Some("10.0.0.3"), false),
            node("pve4", None, false),
        ];
        assert_eq!(
            ssh_address(&c, &nodes, "pve1").as_deref(),
            Some("100.64.0.1")
        );
        assert_eq!(ssh_address(&c, &nodes, "pve2").as_deref(), Some("10.0.0.2"));
        assert_eq!(ssh_address(&c, &nodes, "pve3").as_deref(), Some("pve3.lan"));
        assert_eq!(ssh_address(&c, &nodes, "pve4"), None);
        assert_eq!(ssh_address(&c, &nodes, "nope"), None);
    }
}
