//! The configured Proxmox servers and their pollers.
//!
//! [`Servers`] holds one [`ServerState`] per server in settings. Each server
//! has one [`ApiClient`], built from its config and the Keychain secret, and
//! one poll loop: a GPUI task that ticks every second, asks the server's
//! [`PollClock`] what is due and runs each due request on tokio. Results come
//! back through the entity's weak handle; removing the server (or dropping
//! the entity) drops its loop and in-flight requests, which aborts them.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant, SystemTime};

use gpui::{Context, EventEmitter, Task};
use proxmox_api::tls::{CertProblem, CertTrust, Fingerprint, ObservedTrust, TrustObserver};
use proxmox_api::{
    ApiClient, ApiError, ClusterNode, Endpoint, Resource, Secret, SecretError, SecretStore,
    TaskSummary, Version,
};

use crate::poll::{PollClock, PollKind};
use crate::runtime;
use crate::settings::{ServerConfig, Settings};

/// How often each server's poll loop asks its clock what is due.
const TICK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServersEvent {
    /// Something shown for this server changed (data, error, staleness), or
    /// it was added, edited or removed.
    Changed(String),
    /// The server's certificate was refused; it stops polling until it is
    /// trusted ([`Servers::trust_presented`]) or edited.
    CertProblem(String, CertProblem),
}

/// Why a server is not up to date.
#[derive(Debug)]
pub enum ServerError {
    /// A request failed.
    Api(ApiError),
    /// No secret is stored for the server.
    NoSecret { label: String },
    /// The secret store failed.
    Secret { label: String, error: SecretError },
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
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// One poll's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum PollData {
    Resources(Vec<Resource>),
    Status(Vec<ClusterNode>),
    Tasks(Vec<TaskSummary>),
}

/// What applying a poll result asks of the caller.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Something shown changed: emit `Changed`.
    pub changed: bool,
    /// The server's trust was updated to this system-trusted fingerprint:
    /// save settings and rebuild the client.
    pub record_trust: Option<Fingerprint>,
    /// The certificate was refused: emit `CertProblem`. Polling stops.
    pub cert_problem: Option<CertProblem>,
}

/// One configured server: its config, client, last data and health.
pub struct ServerState {
    pub config: ServerConfig,
    /// `None` when it can't be built (no secret, bad host).
    pub client: Option<ApiClient>,
    pub resources: Vec<Resource>,
    pub nodes: Vec<ClusterNode>,
    pub tasks: Vec<TaskSummary>,
    /// When a poll last succeeded. Not a `Changed` trigger on its own.
    pub last_ok: Option<SystemTime>,
    pub error: Option<ServerError>,
    /// The last poll failed, so the data shown may be out of date.
    pub stale: bool,
    pub cert_problem: Option<CertProblem>,
    observer: Option<TrustObserver>,
    clock: PollClock,
    /// The request in flight (or last run) per kind. Dropping one aborts it.
    requests: HashMap<PollKind, Task<()>>,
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
            error: None,
            stale: false,
            cert_problem: None,
            observer: None,
            clock: PollClock::new(now),
            requests: HashMap::new(),
            _poll: None,
        }
    }

    /// Not polling: no client, or a refused certificate.
    pub fn halted(&self) -> bool {
        self.client.is_none() || self.cert_problem.is_some()
    }

    /// (Re)builds the client from the config and the stored secret, drops
    /// any in-flight requests and restarts the schedule (so status polls at
    /// once). Clears the error and certificate problem.
    fn connect(&mut self, secrets: &dyn SecretStore, now: Instant) {
        self.requests.clear();
        self.clock = PollClock::new(now);
        self.client = None;
        self.observer = None;
        self.cert_problem = None;
        self.error = None;
        let label = self.config.label.clone();
        let secret = match secrets.get(&self.config.id) {
            Ok(Some(secret)) => secret,
            Ok(None) => {
                self.error = Some(ServerError::NoSecret { label });
                return;
            }
            Err(error) => {
                self.error = Some(ServerError::Secret { label, error });
                return;
            }
        };
        match ApiClient::new(self.config.endpoint(), secret, self.config.trust()) {
            Ok((client, observer)) => {
                self.client = Some(client);
                self.observer = Some(observer);
            }
            Err(e) => self.error = Some(ServerError::Api(e)),
        }
    }

    /// Stores one poll's result. `observed` is the trust observer's
    /// snapshot taken right after the request.
    pub fn apply_result(
        &mut self,
        kind: PollKind,
        result: Result<PollData, ApiError>,
        observed: &ObservedTrust,
        wall: SystemTime,
        now: Instant,
    ) -> Outcome {
        self.clock.finished(kind, result.is_ok(), now);
        let mut outcome = Outcome::default();
        match result {
            Ok(data) => {
                outcome.changed = match data {
                    PollData::Resources(v) => replace(&mut self.resources, v),
                    PollData::Status(v) => replace(&mut self.nodes, v),
                    PollData::Tasks(v) => replace(&mut self.tasks, v),
                };
                outcome.changed |= self.error.is_some() || self.stale;
                self.error = None;
                self.stale = false;
                self.last_ok = Some(wall);
                if let Some(fp) = trust_to_record(&self.config, observed) {
                    self.config.record_trust(fp, true);
                    outcome.record_trust = Some(fp);
                }
            }
            Err(e) => {
                if let ApiError::Cert { problem, .. } = &e {
                    self.cert_problem = Some(problem.clone());
                    outcome.cert_problem = Some(problem.clone());
                }
                let message = e.message();
                outcome.changed =
                    !self.stale || self.error.as_ref().map(ServerError::message) != Some(message);
                self.error = Some(ServerError::Api(e));
                self.stale = true;
            }
        }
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

/// The fingerprint to record as system-trusted after a successful request:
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
    /// Loads the servers from settings and starts each one's poll loop.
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
            servers.insert(config, cx);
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

    pub fn ssh_address(&self, server_id: &str, node: &str) -> Option<String> {
        let state = self.state(server_id)?;
        ssh_address(&state.config, &state.nodes, node)
    }

    /// Stores the secret in Keychain and the config in settings, then starts
    /// polling. An existing id is an [`update`](Self::update).
    pub fn add(&mut self, config: ServerConfig, secret: Secret, cx: &mut Context<Self>) {
        if self.state(&config.id).is_some() {
            self.update(config, Some(secret), cx);
            return;
        }
        let secret_error = self.secrets.set(&config.id, &secret).err();
        self.save_settings(|s| s.upsert_server(config.clone()));
        let id = config.id.clone();
        let label = config.label.clone();
        self.insert(config, cx);
        if let Some(error) = secret_error
            && let Some(state) = self.state_mut(&id)
        {
            eprintln!("xorp: could not store the API token for {label}: {error}");
            state.error = Some(ServerError::Secret { label, error });
        }
        cx.emit(ServersEvent::Changed(id));
        cx.notify();
    }

    /// Replaces a server's config (and its secret, if given), saves, and
    /// reconnects. Resumes polling after a certificate problem.
    pub fn update(&mut self, config: ServerConfig, secret: Option<Secret>, cx: &mut Context<Self>) {
        let id = config.id.clone();
        let secrets = self.secrets.clone();
        let Some(state) = self.state_mut(&id) else {
            return;
        };
        let secret_error = secret.and_then(|secret| secrets.set(&id, &secret).err());
        if state.config.endpoint() != config.endpoint() {
            // Another server, perhaps: don't show the old one's data.
            state.resources.clear();
            state.nodes.clear();
            state.tasks.clear();
            state.last_ok = None;
            state.stale = false;
        }
        state.config = config.clone();
        state.connect(secrets.as_ref(), Instant::now());
        if let Some(error) = secret_error {
            eprintln!(
                "xorp: could not store the API token for {}: {error}",
                state.config.label
            );
            let label = state.config.label.clone();
            state.error = Some(ServerError::Secret { label, error });
            state.client = None;
        }
        self.save_settings(|s| s.upsert_server(config));
        cx.emit(ServersEvent::Changed(id));
        cx.notify();
    }

    /// Stops the server's poller, deletes its secret and removes it from
    /// settings.
    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(i) = self.servers.iter().position(|s| s.config.id == id) else {
            return;
        };
        // Drops its poll loop and in-flight requests.
        self.servers.remove(i);
        if let Err(e) = self.secrets.delete(id) {
            eprintln!("xorp: could not delete the API token from Keychain: {e}");
        }
        self.save_settings(|s| {
            s.remove_server(id);
        });
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// The user trusts the certificate `fp`: pin it, save, and reconnect.
    pub fn trust_presented(&mut self, id: &str, fp: Fingerprint, cx: &mut Context<Self>) {
        let secrets = self.secrets.clone();
        let Some(state) = self.state_mut(id) else {
            return;
        };
        state.config.record_trust(fp, false);
        state.connect(secrets.as_ref(), Instant::now());
        self.save_trust(id, fp, false);
        cx.emit(ServersEvent::Changed(id.to_owned()));
        cx.notify();
    }

    /// Makes `kind` due now for server `id` (unless it is in flight) and
    /// starts it.
    pub fn poll_now(&mut self, id: &str, kind: PollKind, cx: &mut Context<Self>) {
        if let Some(state) = self.state_mut(id) {
            state.clock.poll_now(kind, Instant::now());
            self.tick(id, cx);
        }
    }

    fn state_mut(&mut self, id: &str) -> Option<&mut ServerState> {
        self.servers.iter_mut().find(|s| s.config.id == id)
    }

    fn insert(&mut self, config: ServerConfig, cx: &mut Context<Self>) {
        let id = config.id.clone();
        let mut state = ServerState::new(config, Instant::now());
        state.connect(self.secrets.as_ref(), Instant::now());
        state._poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let alive = this.update(cx, |servers, cx| servers.tick(&id, cx));
                if !matches!(alive, Ok(true)) {
                    break;
                }
                cx.background_executor().timer(TICK).await;
            }
        }));
        self.servers.push(state);
    }

    /// Starts every due request of server `id`. `false` once the server is
    /// gone, which ends its loop.
    fn tick(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(state) = self.state_mut(id) else {
            return false;
        };
        if state.halted() {
            return true;
        }
        let (Some(client), Some(observer)) = (state.client.clone(), state.observer.clone()) else {
            return true;
        };
        let now = Instant::now();
        for kind in PollKind::ALL {
            if !state.clock.due(kind, now) {
                continue;
            }
            state.clock.started(kind, now);
            let work = request(client.clone(), observer.clone(), kind);
            let id = id.to_owned();
            let task = cx.spawn(async move |this, cx| {
                let (result, observed) = work.await;
                let _ = this.update(cx, |servers, cx| {
                    servers.on_result(&id, kind, result, observed, cx)
                });
            });
            state.requests.insert(kind, task);
        }
        true
    }

    fn on_result(
        &mut self,
        id: &str,
        kind: PollKind,
        result: Result<PollData, ApiError>,
        observed: ObservedTrust,
        cx: &mut Context<Self>,
    ) {
        let secrets = self.secrets.clone();
        let Some(state) = self.state_mut(id) else {
            return;
        };
        let outcome =
            state.apply_result(kind, result, &observed, SystemTime::now(), Instant::now());
        if let Some(fp) = outcome.record_trust {
            // A new client so the recorded trust is the one checked against.
            state.connect(secrets.as_ref(), Instant::now());
            self.save_trust(id, fp, true);
        }
        if let Some(problem) = outcome.cert_problem {
            cx.emit(ServersEvent::CertProblem(id.to_owned(), problem));
        }
        if outcome.changed {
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

/// Runs one poll on tokio; yields its result and the trust snapshot taken
/// right after it.
fn request(
    client: ApiClient,
    observer: TrustObserver,
    kind: PollKind,
) -> impl Future<Output = (Result<PollData, ApiError>, ObservedTrust)> {
    let host = client.host().to_owned();
    let work = on_tokio(async move {
        let result = match kind {
            PollKind::Resources => client.cluster_resources().await.map(PollData::Resources),
            PollKind::Status => client.cluster_status().await.map(PollData::Status),
            PollKind::Tasks => client.cluster_tasks().await.map(PollData::Tasks),
        };
        (result, observer.snapshot())
    });
    async move {
        work.await
            .unwrap_or_else(|| (Err(task_stopped(host)), ObservedTrust::default()))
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

    fn apply(
        state: &mut ServerState,
        kind: PollKind,
        result: Result<PollData, ApiError>,
        observed: &ObservedTrust,
    ) -> Outcome {
        state.clock.started(kind, Instant::now());
        state.apply_result(kind, result, observed, SystemTime::now(), Instant::now())
    }

    #[test]
    fn success_stores_data_and_reports_only_changes() {
        let mut s = ServerState::new(config("a"), Instant::now());
        let nodes = vec![node("pve1", Some("10.0.0.1"), true)];
        let none = ObservedTrust::default();

        let out = apply(
            &mut s,
            PollKind::Status,
            Ok(PollData::Status(nodes.clone())),
            &none,
        );
        assert_eq!(
            out,
            Outcome {
                changed: true,
                ..Outcome::default()
            }
        );
        assert_eq!(s.nodes, nodes);
        assert!(s.last_ok.is_some() && !s.stale && s.error.is_none());
        assert!(!s.clock.in_flight(PollKind::Status));

        let first_ok = s.last_ok;
        let out = apply(
            &mut s,
            PollKind::Status,
            Ok(PollData::Status(nodes.clone())),
            &none,
        );
        assert!(!out.changed, "same data: no re-render");
        assert!(s.last_ok >= first_ok);

        let out = apply(
            &mut s,
            PollKind::Tasks,
            Ok(PollData::Tasks(Vec::new())),
            &none,
        );
        assert!(!out.changed, "empty tasks into empty tasks");
        assert_eq!(s.nodes, nodes, "other kinds untouched");
    }

    #[test]
    fn failure_keeps_data_and_marks_stale() {
        let mut s = ServerState::new(config("a"), Instant::now());
        let nodes = vec![node("pve1", Some("10.0.0.1"), true)];
        let none = ObservedTrust::default();
        apply(
            &mut s,
            PollKind::Status,
            Ok(PollData::Status(nodes.clone())),
            &none,
        );

        let out = apply(&mut s, PollKind::Resources, Err(timeout()), &none);
        assert!(out.changed);
        assert_eq!(out.record_trust, None);
        assert_eq!(out.cert_problem, None);
        assert!(s.stale);
        assert_eq!(
            s.error.as_ref().unwrap().message(),
            "pve.lan didn't answer within 10 seconds."
        );
        assert_eq!(s.nodes, nodes, "data kept");

        let out = apply(&mut s, PollKind::Tasks, Err(timeout()), &none);
        assert!(!out.changed, "same failure again: nothing new to show");

        let out = apply(
            &mut s,
            PollKind::Tasks,
            Err(ApiError::Unauthorized {
                host: "pve.lan".into(),
            }),
            &none,
        );
        assert!(out.changed, "a different error is shown");

        let out = apply(
            &mut s,
            PollKind::Status,
            Ok(PollData::Status(nodes.clone())),
            &none,
        );
        assert!(
            out.changed,
            "recovery clears the error even with the same data"
        );
        assert!(!s.stale && s.error.is_none());
    }

    #[test]
    fn failures_back_off_through_the_clock() {
        let t0 = Instant::now();
        let mut s = ServerState::new(config("a"), t0);
        let none = ObservedTrust::default();
        s.clock.started(PollKind::Resources, t0);
        s.apply_result(
            PollKind::Resources,
            Err(timeout()),
            &none,
            SystemTime::now(),
            t0,
        );
        assert!(
            !s.clock
                .due(PollKind::Resources, t0 + Duration::from_secs(4))
        );
        assert!(
            s.clock
                .due(PollKind::Resources, t0 + Duration::from_secs(5))
        );
    }

    #[test]
    fn system_accepted_trust_is_recorded_when_new() {
        let a = Fingerprint::of_der(b"a");
        let b = Fingerprint::of_der(b"b");
        let empty = PollData::Tasks(Vec::new());

        // First contact (Unknown): recorded as system-trusted.
        let mut s = ServerState::new(config("x"), Instant::now());
        let out = apply(&mut s, PollKind::Tasks, Ok(empty.clone()), &system(a));
        assert_eq!(out.record_trust, Some(a));
        assert_eq!(s.config.trust(), CertTrust::System { last: a });

        // Same certificate again: nothing to save.
        let out = apply(&mut s, PollKind::Tasks, Ok(empty.clone()), &system(a));
        assert_eq!(out.record_trust, None);

        // A renewal the system trusts: recorded.
        let out = apply(&mut s, PollKind::Tasks, Ok(empty.clone()), &system(b));
        assert_eq!(out.record_trust, Some(b));
        assert_eq!(s.config.trust(), CertTrust::System { last: b });

        // Not accepted by the system (a pin matched): nothing recorded.
        let mut p = ServerState::new(config("p"), Instant::now());
        p.config.record_trust(a, false);
        let pinned = ObservedTrust {
            accepted_by_system: false,
            ..system(a)
        };
        let out = apply(&mut p, PollKind::Tasks, Ok(empty.clone()), &pinned);
        assert_eq!(out.record_trust, None);
        assert_eq!(p.config.trust(), CertTrust::Pinned(a));

        // No presented fingerprint recorded: nothing to save.
        let mut u = ServerState::new(config("u"), Instant::now());
        let blank = ObservedTrust {
            presented: None,
            ..system(a)
        };
        assert_eq!(
            apply(&mut u, PollKind::Tasks, Ok(empty), &blank).record_trust,
            None
        );

        // Never from a failed request, even if the check accepted it.
        let out = apply(&mut u, PollKind::Tasks, Err(timeout()), &system(a));
        assert_eq!(out.record_trust, None);
        assert_eq!(u.config.trust(), CertTrust::Unknown);
    }

    #[test]
    fn cert_error_halts_until_reconnected() {
        let a = Fingerprint::of_der(b"a");
        let secrets = MemorySecrets::new();
        secrets.set("x", &Secret::new("s3cret")).unwrap();
        let mut s = ServerState::new(config("x"), Instant::now());
        s.connect(&secrets, Instant::now());
        assert!(!s.halted());

        let problem = CertProblem::Untrusted { presented: a };
        let err = ApiError::Cert {
            host: "pve.lan".into(),
            problem: problem.clone(),
        };
        let out = apply(
            &mut s,
            PollKind::Status,
            Err(err),
            &ObservedTrust::default(),
        );
        assert_eq!(out.cert_problem, Some(problem.clone()));
        assert!(out.changed);
        assert_eq!(s.cert_problem, Some(problem));
        assert!(s.halted(), "no more polling against a refused certificate");

        // Trusting it (or editing the server) reconnects and resumes.
        s.config.record_trust(a, false);
        s.connect(&secrets, Instant::now());
        assert!(!s.halted());
        assert!(s.cert_problem.is_none() && s.error.is_none());
        assert!(
            s.clock.due(PollKind::Status, Instant::now()),
            "status on connect"
        );
    }

    #[test]
    fn missing_secret_does_not_poll() {
        let secrets = MemorySecrets::new();
        let mut s = ServerState::new(config("x"), Instant::now());
        s.connect(&secrets, Instant::now());
        assert!(s.halted());
        assert!(s.client.is_none());
        assert_eq!(
            s.error.as_ref().unwrap().message(),
            "No API token in Keychain for Lab. Edit the server to add it."
        );
    }

    #[test]
    fn bad_host_is_an_error_not_a_client() {
        let secrets = MemorySecrets::new();
        secrets.set("x", &Secret::new("s3cret")).unwrap();
        let mut s = ServerState::new(config("x"), Instant::now());
        s.config.host = "bad host/name".into();
        s.connect(&secrets, Instant::now());
        assert!(s.halted());
        assert!(matches!(
            s.error,
            Some(ServerError::Api(ApiError::Connect { .. }))
        ));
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
