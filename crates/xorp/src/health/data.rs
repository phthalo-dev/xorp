//! The server health page's data: per node, its ZFS pools, disks and recent
//! tasks (for failures and their retries), fetched only while the page is visible.
//!
//! Like a node overview's [`NodeData`](crate::charts::data::NodeData), it
//! runs a 1 s timer only while visible; hidden, it sends nothing. Each
//! online node is asked for its three calls together when never fetched, or
//! [`HEALTH_INTERVAL`] after its last answer. Answers are kept only if the
//! server still points where it did when they were sent.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, UNIX_EPOCH};

use gpui::{App, Context, Entity, EventEmitter, Subscription, Task};
use proxmox_api::{ApiClient, ApiError, Disk, Resource, TaskSummary, ZfsPool};

use crate::charts::data::{endpoint_gen, state_stale, tick_timer};
use crate::health::problems::{
    FAILED_WINDOW, HeaderState, HealthInput, NodeHealth, Problem, problems,
};
use crate::poll::PollKind;
use crate::servers::{ServerState, Servers, ServersEvent, on_tokio, task_stopped};
use crate::sidebar::local_hh_mm;
use crate::tasks::unix_now;

/// How often each node's health is fetched again while the page is visible.
pub const HEALTH_INTERVAL: Duration = Duration::from_secs(300);

/// The poll kinds the header waits on: each must answer once since the
/// server last (re)connected or changed endpoint before it says anything
/// but `Checking`.
const CHECKED_KINDS: [PollKind; 3] = [PollKind::Resources, PollKind::Status, PollKind::Tasks];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthDataEvent {
    /// The header, the problems or a node's access changed.
    Changed,
}

/// Whether a node's health calls could be read, for the muted line under
/// the problems. The worst of the node's three calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskAccess {
    Ok,
    /// A 403: the token may not read it. Not a problem.
    Denied,
    /// Another error; its UI text.
    Error(String),
}

impl DiskAccess {
    /// `Denied` over `Error` over `Ok`.
    fn rank(&self) -> u8 {
        match self {
            DiskAccess::Ok => 0,
            DiskAccess::Error(_) => 1,
            DiskAccess::Denied => 2,
        }
    }

    /// `self`, worsened by `result`'s error, if any.
    fn worst<T>(self, result: &Result<T, ApiError>) -> DiskAccess {
        let this = match result {
            Ok(_) => DiskAccess::Ok,
            Err(ApiError::Forbidden { .. }) => DiskAccess::Denied,
            Err(e) => DiskAccess::Error(e.message()),
        };
        if this.rank() > self.rank() {
            this
        } else {
            self
        }
    }
}

/// One node's three answers.
struct Fetched {
    zfs: Result<Vec<ZfsPool>, ApiError>,
    disks: Result<Vec<Disk>, ApiError>,
    tasks: Result<Vec<TaskSummary>, ApiError>,
}

/// Runs `node`'s three calls together on tokio.
fn fetch(client: ApiClient, node: String, since: i64) -> impl Future<Output = Fetched> {
    let host = client.host().to_owned();
    let (c, n) = (client.clone(), node.clone());
    let zfs = on_tokio(async move { c.node_zfs(&n).await });
    let (c, n) = (client.clone(), node.clone());
    let disks = on_tokio(async move { c.node_disks(&n).await });
    let tasks = on_tokio(async move { client.node_tasks(&node, since).await });
    async move {
        Fetched {
            zfs: zfs.await.unwrap_or_else(|| Err(task_stopped(host.clone()))),
            disks: disks
                .await
                .unwrap_or_else(|| Err(task_stopped(host.clone()))),
            tasks: tasks.await.unwrap_or_else(|| Err(task_stopped(host))),
        }
    }
}

/// The nodes whose resource status is `online`.
fn online_nodes(state: Option<&ServerState>) -> Vec<String> {
    state
        .into_iter()
        .flat_map(|s| &s.resources)
        .filter_map(|r| match r {
            Resource::Node { node, status, .. } if status == "online" => Some(node.clone()),
            _ => None,
        })
        .collect()
}

/// What the page shows, to tell whether it changed.
#[derive(PartialEq)]
struct Shown {
    header: HeaderState,
    problems: Vec<Problem>,
    access: BTreeMap<String, DiskAccess>,
}

/// One server's health page data. Created hidden; the workspace calls
/// [`set_visible`](Self::set_visible) as the page is shown and hidden.
///
/// The fields are for reading; change them only through the methods.
pub struct HealthData {
    pub server: String,
    /// Per online node, what was fetched (absent: not fetched yet).
    pub per_node: BTreeMap<String, NodeHealth>,
    /// Per fetched node, whether its calls could be read.
    pub access: BTreeMap<String, DiskAccess>,
    pub visible: bool,
    servers: Entity<Servers>,
    /// The server's endpoint generation the data is for (`None`: removed).
    endpoint_gen: Option<u64>,
    /// When each node is next due; absent: never answered (due).
    next_due: BTreeMap<String, Instant>,
    /// The request in flight per node. Dropping one aborts it.
    requests: BTreeMap<String, Task<()>>,
    /// Nodes refreshed while in flight: due again as soon as they answer.
    again: BTreeSet<String>,
    /// The 1 s timer; only while visible.
    timer: Option<Task<()>>,
    /// What was last told as shown.
    shown: Option<Shown>,
    _servers_sub: Subscription,
    /// Tests: how many times `refresh_all` ran.
    #[cfg(test)]
    refreshes: usize,
}

impl EventEmitter<HealthDataEvent> for HealthData {}

impl HealthData {
    /// Server `server`'s health. Hidden: nothing is fetched until shown.
    pub fn new(servers: Entity<Servers>, server: String, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe(&servers, |this, _, event, cx| this.on_servers(event, cx));
        let endpoint = endpoint_gen(&servers, &server, cx);
        let mut data = HealthData {
            server,
            per_node: BTreeMap::new(),
            access: BTreeMap::new(),
            visible: false,
            servers,
            endpoint_gen: endpoint,
            next_due: BTreeMap::new(),
            requests: BTreeMap::new(),
            again: BTreeSet::new(),
            timer: None,
            shown: None,
            _servers_sub: sub,
            #[cfg(test)]
            refreshes: 0,
        };
        data.shown = Some(data.shown(cx));
        data
    }

    /// Shows or hides the page's data. Shown, it fetches what is due at
    /// once and then checks every second; hidden, it sends nothing (answers
    /// already on the way are still kept).
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        if !visible {
            self.timer = None;
            return;
        }
        self.timer = Some(tick_timer(cx, Self::tick));
        self.tick(cx);
    }

    /// ⌘⇧R: every node again, at once; one in flight as soon as it
    /// answers (it isn't restarted, so key repeat sends nothing more).
    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.refreshes += 1;
        }
        self.next_due.clear();
        self.again.extend(self.requests.keys().cloned());
        self.tick(cx);
    }

    /// Tests: how many times `refresh_all` ran.
    #[cfg(test)]
    pub(crate) fn refreshes(&self) -> usize {
        self.refreshes
    }

    /// Tests: a request is in flight.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        !self.requests.is_empty()
    }

    /// The page header: `Unreachable` while the server isn't up to date,
    /// else `Checking` until resources, status and tasks have each answered
    /// since the server last (re)connected or changed endpoint, else the
    /// problem count.
    pub fn header(&self, cx: &App) -> HeaderState {
        self.header_for(&self.problems(cx), cx)
    }

    fn header_for(&self, problems: &[Problem], cx: &App) -> HeaderState {
        let state = self.servers.read(cx).state(&self.server);
        if state_stale(state) {
            let message = state
                .and_then(ServerState::error)
                .map(|e| e.message())
                .unwrap_or_default();
            return HeaderState::Unreachable { message };
        }
        let answered = |kind| state.is_some_and(|s| s.answered_since_connect(kind));
        if !CHECKED_KINDS.into_iter().all(answered) {
            return HeaderState::Checking;
        }
        match problems.len() {
            0 => HeaderState::Healthy,
            n => HeaderState::Problems(n),
        }
    }

    /// Every problem with the server, in display order.
    pub fn problems(&self, cx: &App) -> Vec<Problem> {
        let Some(state) = self.servers.read(cx).state(&self.server) else {
            return Vec::new();
        };
        let input = HealthInput {
            server: &self.server,
            resources: &state.resources,
            status: &state.nodes,
            quorum: state.quorum.as_ref(),
            cluster_tasks: &state.tasks,
            per_node: &self.per_node,
        };
        let local_hm =
            |t: i64| local_hh_mm(UNIX_EPOCH + Duration::from_secs(u64::try_from(t).unwrap_or(0)));
        problems(&input, unix_now(), &local_hm)
    }

    fn shown(&self, cx: &App) -> Shown {
        let problems = self.problems(cx);
        Shown {
            header: self.header_for(&problems, cx),
            problems,
            access: self.access.clone(),
        }
    }

    /// Emits `Changed` if what the page shows changed since last told.
    fn tell(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown(cx);
        if self.shown.as_ref() != Some(&shown) {
            self.shown = Some(shown);
            cx.emit(HealthDataEvent::Changed);
            cx.notify();
        }
    }

    fn on_servers(&mut self, event: &ServersEvent, cx: &mut Context<Self>) {
        match event {
            ServersEvent::Reset(id) if *id == self.server => {
                self.reset(cx);
                self.tick(cx);
            }
            ServersEvent::Changed(id) if *id == self.server => self.tick(cx),
            _ => {}
        }
    }

    /// The server was removed or now points elsewhere: drop what was
    /// fetched and what is in flight, and wait for fresh answers.
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.requests.clear();
        self.again.clear();
        self.next_due.clear();
        self.per_node.clear();
        self.access.clear();
        self.endpoint_gen = endpoint_gen(&self.servers, &self.server, cx);
    }

    /// Re-reads the server: a new endpoint resets; nodes no longer online
    /// are dropped. The online nodes.
    fn sync(&mut self, cx: &mut Context<Self>) -> Vec<String> {
        if endpoint_gen(&self.servers, &self.server, cx) != self.endpoint_gen {
            self.reset(cx);
        }
        let online = online_nodes(self.servers.read(cx).state(&self.server));
        let keep = |node: &String| online.contains(node);
        self.per_node.retain(|node, _| keep(node));
        self.access.retain(|node, _| keep(node));
        self.next_due.retain(|node, _| keep(node));
        self.requests.retain(|node, _| keep(node));
        self.again.retain(|node| keep(node));
        online
    }

    /// Re-reads the server, sends what is due (if visible) and tells the
    /// view if what it shows changed.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let online = self.sync(cx);
        if self.visible {
            self.send_due(online, cx);
        }
        self.tell(cx);
    }

    fn send_due(&mut self, online: Vec<String>, cx: &mut Context<Self>) {
        let Some((client, sent_gen)) = self.servers.read(cx).client_for(&self.server) else {
            return;
        };
        let now = cx.background_executor().now();
        let since = unix_now() - FAILED_WINDOW;
        for node in online {
            let due = self.next_due.get(&node).is_none_or(|next| now >= *next);
            if !due || self.requests.contains_key(&node) {
                continue;
            }
            let work = fetch(client.clone(), node.clone(), since);
            let answered = node.clone();
            let task = cx.spawn(async move |this, cx| {
                let fetched = work.await;
                let _ = this.update(cx, |data, cx| {
                    data.on_fetched(answered, sent_gen, fetched, cx)
                });
            });
            self.requests.insert(node, task);
        }
    }

    fn on_fetched(
        &mut self,
        node: String,
        sent_gen: u64,
        fetched: Fetched,
        cx: &mut Context<Self>,
    ) {
        self.requests.remove(&node);
        if endpoint_gen(&self.servers, &self.server, cx) != Some(sent_gen)
            || self.endpoint_gen != Some(sent_gen)
        {
            // For a server that was removed or now points elsewhere.
            return;
        }
        if !online_nodes(self.servers.read(cx).state(&self.server)).contains(&node) {
            return;
        }
        let again = self.again.remove(&node);
        if !again {
            let now = cx.background_executor().now();
            self.next_due.insert(node.clone(), now + HEALTH_INTERVAL);
        }
        let access = DiskAccess::Ok
            .worst(&fetched.zfs)
            .worst(&fetched.disks)
            .worst(&fetched.tasks);
        let health = NodeHealth {
            zfs: fetched.zfs.ok(),
            disks: fetched.disks.ok(),
            tasks: fetched.tasks.unwrap_or_default(),
        };
        self.per_node.insert(node.clone(), health);
        self.access.insert(node, access);
        if again {
            // Refreshed while in flight: ask now (if visible), not on the
            // next tick.
            self.tick(cx);
        } else {
            self.tell(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Instant, SystemTime};

    use gpui::{AppContext, TestAppContext};
    use proxmox_api::test_support::{
        HttpRequest, HttpServer, Reply, ok, reply, self_signed, serve_http,
    };
    use proxmox_api::tls::Fingerprint;
    use proxmox_api::{ClusterStatus, MemorySecrets, SecretStore, parse_resources};

    use super::*;
    use crate::health::problems::ProblemKind;
    use crate::poll::PollKind;
    use crate::servers::{Job, PollData};
    use crate::settings::{ServerConfig, Settings};

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    const ZFS: &str = r#"{"data":[{"name":"rpool","health":"ONLINE"}]}"#;
    const DENIED: &str = "403 Permission check failed (/nodes/pve1, Sys.Audit)";

    /// What the canned Proxmox answers.
    struct Canned {
        resources: String,
        /// Paths (`/nodes/{node}/…`) that answer with this status line.
        fail: Vec<(&'static str, &'static str)>,
        /// Nodes whose one disk reports `FAILED`.
        failed_disks: Vec<&'static str>,
    }

    /// `pve1` online, and `pve2` with status `pve2`.
    fn resources_json(pve2: &str) -> String {
        format!(
            r#"{{"data":[{{"id":"node/pve1","type":"node","node":"pve1","status":"online"}},{{"id":"node/pve2","type":"node","node":"pve2","status":"{pve2}"}}]}}"#
        )
    }

    fn resources(pve2: &str) -> Vec<Resource> {
        parse_resources(&resources_json(pve2)).unwrap()
    }

    /// The node of a `/nodes/{node}/…` path.
    fn node_of(path: &str) -> &str {
        path.split("/nodes/")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or_default()
    }

    fn answer(canned: &Mutex<Canned>, r: &HttpRequest) -> Reply {
        let canned = canned.lock().unwrap();
        let path = r.target.split('?').next().unwrap_or_default();
        if let Some((_, status)) = canned.fail.iter().find(|(p, _)| path.ends_with(p)) {
            return reply(status, r#"{"data":null}"#);
        }
        if path.ends_with("/version") {
            ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
        } else if path.ends_with("/cluster/resources") {
            ok(&canned.resources)
        } else if path.contains("/cluster/") {
            ok(r#"{"data":[]}"#)
        } else if path.ends_with("/disks/zfs") {
            ok(ZFS)
        } else if path.ends_with("/disks/list") {
            let health = if canned.failed_disks.contains(&node_of(path)) {
                "FAILED"
            } else {
                "PASSED"
            };
            ok(&format!(
                r#"{{"data":[{{"devpath":"/dev/sda","model":"X","health":"{health}"}}]}}"#
            ))
        } else if path.ends_with("/tasks") {
            ok(r#"{"data":[]}"#)
        } else {
            reply("404 Not Found", r#"{"data":null}"#)
        }
    }

    /// Holds back the canned server's answer to one path until released
    /// (or 15 s, so a failed test can't hang the run). Waits on a thread of
    /// the canned server's own runtime, never the app's.
    #[derive(Default)]
    struct Gate {
        held: Mutex<Option<&'static str>>,
        open: Condvar,
    }

    impl Gate {
        fn hold(&self, path: &'static str) {
            *self.held.lock().unwrap() = Some(path);
        }

        fn release(&self) {
            *self.held.lock().unwrap() = None;
            self.open.notify_all();
        }

        fn pass(&self, target: &str) {
            let deadline = Instant::now() + secs(15);
            let mut held = self.held.lock().unwrap();
            while held.is_some_and(|path| target.contains(path)) {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                held = self.open.wait_timeout(held, left).unwrap().0;
            }
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        gate: Arc<Gate>,
        server: HttpServer,
        /// The canned server's own runtime, so a held answer can't starve
        /// the app's.
        server_rt: tokio::runtime::Runtime,
        canned: Arc<Mutex<Canned>>,
        servers: Entity<Servers>,
    }

    /// Server `s1` pinned to a canned server on 127.0.0.1, with a client
    /// and `pve1` and `pve2` online.
    fn env(cx: &mut TestAppContext) -> Env {
        let leaf = self_signed(&["pve.test"]);
        let canned = Arc::new(Mutex::new(Canned {
            resources: resources_json("online"),
            fail: Vec::new(),
            failed_disks: Vec::new(),
        }));
        let handler_canned = canned.clone();
        let gate = Arc::new(Gate::default());
        let handler_gate = gate.clone();
        let server_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap();
        let server = server_rt.block_on(serve_http(&leaf, move |r| {
            // Off the worker: tasks queued on it (a new connection's) must
            // still run while this waits.
            tokio::task::block_in_place(|| handler_gate.pass(&r.target));
            answer(&handler_canned, r)
        }));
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
        servers.update(cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test("s1", resources("online"), cx);
        });
        Env {
            _dir: dir,
            gate,
            server,
            server_rt,
            canned,
            servers,
        }
    }

    impl Env {
        fn data(&self, cx: &mut TestAppContext) -> Entity<HealthData> {
            let servers = self.servers.clone();
            cx.new(|cx| HealthData::new(servers, "s1".into(), cx))
        }

        /// The request targets the canned server saw from `from` on that
        /// contain `needle`.
        fn count(&self, from: usize, needle: &str) -> usize {
            self.server.requests()[from..]
                .iter()
                .filter(|r| r.target.contains(needle))
                .count()
        }

        fn mark(&self) -> usize {
            self.server.requests().len()
        }

        /// One of each health call for `node` since `from`.
        fn one_round(&self, from: usize, node: &str) -> bool {
            [
                format!("/nodes/{node}/disks/zfs"),
                format!("/nodes/{node}/disks/list"),
                format!("/nodes/{node}/tasks?"),
            ]
            .iter()
            .all(|p| self.count(from, p) == 1)
        }

        /// Stores `resources` as a fresh poll answer and announces it.
        fn resources(&self, resources: Vec<Resource>, cx: &mut TestAppContext) {
            self.servers.update(cx, |s, cx| {
                s.set_resources_for_test("s1", resources, cx);
                s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
            });
        }

        /// Applies `job` as server `s1`'s answer for `kind`.
        fn apply(&self, kind: PollKind, job: Job, cx: &mut TestAppContext) {
            self.servers.update(cx, |s, cx| {
                s.edit_state_for_test(
                    "s1",
                    |state| {
                        state.apply_job(kind, job, SystemTime::now(), Instant::now());
                    },
                    cx,
                )
            });
        }

        /// Resources, status and tasks each answer once, as the canned
        /// server would.
        fn answer_all(&self, cx: &mut TestAppContext) {
            self.servers.update(cx, |s, cx| {
                s.set_resources_for_test("s1", resources("online"), cx)
            });
            let status = ClusterStatus {
                nodes: Vec::new(),
                quorum: None,
            };
            self.apply(
                PollKind::Status,
                Job::Poll(Ok(PollData::Status(status))),
                cx,
            );
            self.apply(
                PollKind::Tasks,
                Job::Poll(Ok(PollData::Tasks(Vec::new()))),
                cx,
            );
        }

        fn stop(self, cx: &mut TestAppContext) {
            self.gate.release();
            self.servers.update(cx, |s, cx| s.remove("s1", cx));
            cx.run_until_parked();
            self.server_rt.block_on(self.server.stop());
        }
    }

    /// Runs GPUI until `done`, letting real requests on tokio answer.
    fn wait(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = Instant::now() + secs(10);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn settle(data: &Entity<HealthData>, cx: &mut TestAppContext) {
        wait(cx, "requests to answer", |cx| {
            data.read_with(cx, |d, _| !d.busy())
        });
    }

    /// Moves the fake clock on `n` seconds, a second at a time, letting
    /// each tick's requests answer.
    fn advance(data: &Entity<HealthData>, n: u64, cx: &mut TestAppContext) {
        for _ in 0..n {
            cx.executor().advance_clock(secs(1));
            settle(data, cx);
        }
    }

    fn changes(data: &Entity<HealthData>, cx: &mut TestAppContext) -> Arc<Mutex<usize>> {
        let count = Arc::new(Mutex::new(0));
        let sink = count.clone();
        cx.update(|cx| {
            cx.subscribe(data, move |_, _: &HealthDataEvent, _| {
                *sink.lock().unwrap() += 1
            })
            .detach()
        });
        count
    }

    fn show(data: &Entity<HealthData>, cx: &mut TestAppContext) {
        data.update(cx, |d, cx| d.set_visible(true, cx));
        settle(data, cx);
    }

    #[test]
    fn fetches_only_when_visible() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        for _ in 0..20 {
            cx.executor().advance_clock(HEALTH_INTERVAL);
            cx.run_until_parked();
        }
        assert_eq!(env.count(0, "/nodes/"), 0, "hidden sends nothing");

        show(&data, &mut cx);
        assert!(env.one_round(0, "pve1"), "{:?}", env.server.requests());
        let tasks = env
            .server
            .requests()
            .into_iter()
            .find(|r| r.target.contains("/nodes/pve1/tasks?"))
            .unwrap()
            .target;
        assert!(!tasks.contains("errors="), "{tasks}");
        let since: i64 = tasks
            .split("since=")
            .nth(1)
            .and_then(|s| s.split('&').next())
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("no since: {tasks}"));
        assert!(
            (crate::tasks::unix_now() - FAILED_WINDOW - since).abs() <= 5,
            "{since}"
        );
        data.read_with(&cx, |d, _| {
            let pve1 = &d.per_node["pve1"];
            assert_eq!(pve1.zfs.as_ref().map(Vec::len), Some(1));
            assert_eq!(pve1.disks.as_ref().map(Vec::len), Some(1));
            assert_eq!(d.access["pve1"], DiskAccess::Ok);
        });

        // Hidden again: nothing more.
        data.update(&mut cx, |d, cx| d.set_visible(false, cx));
        let mark = env.mark();
        for _ in 0..20 {
            cx.executor().advance_clock(HEALTH_INTERVAL);
            cx.run_until_parked();
        }
        assert_eq!(env.count(mark, "/nodes/"), 0);
        env.stop(&mut cx);
    }

    #[test]
    fn offline_node_is_not_fetched() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        env.servers.update(&mut cx, |s, cx| {
            s.set_resources_for_test("s1", resources("offline"), cx)
        });
        let data = env.data(&mut cx);
        show(&data, &mut cx);
        advance(&data, 5, &mut cx);
        assert!(env.one_round(0, "pve1"));
        assert_eq!(env.count(0, "/nodes/pve2/"), 0);

        // Online: fetched. Offline again: its entries are dropped.
        env.resources(resources("online"), &mut cx);
        settle(&data, &mut cx);
        assert!(env.one_round(0, "pve2"));
        data.read_with(&cx, |d, _| {
            assert!(d.per_node.contains_key("pve2") && d.access.contains_key("pve2"))
        });
        env.resources(resources("offline"), &mut cx);
        data.read_with(&cx, |d, _| {
            assert!(!d.per_node.contains_key("pve2") && !d.access.contains_key("pve2"));
            assert!(d.per_node.contains_key("pve1"));
        });
        env.stop(&mut cx);
    }

    #[test]
    fn refetches_after_interval() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        // Past `Checking` before the server's own polls (answered on tokio,
        // at their own pace) can end it, so they change nothing shown.
        env.answer_all(&mut cx);
        show(&data, &mut cx);
        let changed = changes(&data, &mut cx);
        let mark = env.mark();
        advance(&data, HEALTH_INTERVAL.as_secs() - 1, &mut cx);
        assert_eq!(env.count(mark, "/nodes/"), 0);
        advance(&data, 1, &mut cx);
        assert!(env.one_round(mark, "pve1"));
        assert!(env.one_round(mark, "pve2"));
        assert_eq!(*changed.lock().unwrap(), 0, "the same answers again");
        env.stop(&mut cx);
    }

    #[test]
    fn refresh_all_fetches_now() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        show(&data, &mut cx);
        let mark = env.mark();
        data.update(&mut cx, |d, cx| d.refresh_all(cx));
        settle(&data, &mut cx);
        assert!(env.one_round(mark, "pve1"));
        assert!(env.one_round(mark, "pve2"));
        data.read_with(&cx, |d, _| assert_eq!(d.refreshes(), 1));
        env.stop(&mut cx);
    }

    #[test]
    fn disk_403_is_a_note_not_a_problem() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        {
            let mut canned = env.canned.lock().unwrap();
            canned.fail = vec![
                ("/nodes/pve1/disks/list", DENIED),
                ("/nodes/pve1/tasks", "500 Internal Server Error"),
                ("/nodes/pve2/disks/zfs", "500 Internal Server Error"),
            ];
            canned.failed_disks = vec!["pve1", "pve2"];
        }
        let data = env.data(&mut cx);
        show(&data, &mut cx);
        data.read_with(&cx, |d, cx| {
            assert_eq!(d.access["pve1"], DiskAccess::Denied, "403 beats 500");
            assert_eq!(d.per_node["pve1"].disks, None);
            assert!(d.per_node["pve1"].zfs.is_some());
            let DiskAccess::Error(message) = &d.access["pve2"] else {
                panic!("{:?}", d.access["pve2"]);
            };
            assert!(message.contains("500"), "{message}");
            assert_eq!(d.per_node["pve2"].zfs, None);
            let disks: Vec<_> = d
                .problems(cx)
                .into_iter()
                .filter(|p| p.kind == ProblemKind::Disk)
                .map(|p| p.text)
                .collect();
            assert_eq!(disks.len(), 1, "{disks:?}");
            assert!(disks[0].ends_with("on pve2"), "{disks:?}");
        });
        env.stop(&mut cx);
    }

    #[test]
    fn checking_until_all_kinds_answered() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        let header = |cx: &TestAppContext| data.read_with(cx, |d, cx| d.header(cx));
        assert_eq!(header(&cx), HeaderState::Checking);
        env.servers.update(&mut cx, |s, cx| {
            s.set_resources_for_test("s1", resources("online"), cx)
        });
        assert_eq!(header(&cx), HeaderState::Checking);
        let status = ClusterStatus {
            nodes: Vec::new(),
            quorum: None,
        };
        env.apply(
            PollKind::Status,
            Job::Poll(Ok(PollData::Status(status))),
            &mut cx,
        );
        assert_eq!(header(&cx), HeaderState::Checking);
        env.apply(
            PollKind::Tasks,
            Job::Poll(Ok(PollData::Tasks(Vec::new()))),
            &mut cx,
        );
        assert_eq!(header(&cx), HeaderState::Healthy);
        env.stop(&mut cx);
    }

    /// Opened on a server that already answered everything since it
    /// connected: no `Checking` wait for the next (60 s) status poll.
    #[test]
    fn not_checking_when_opened_after_answers() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        env.answer_all(&mut cx);
        let data = env.data(&mut cx);
        assert_eq!(
            data.read_with(&cx, |d, cx| d.header(cx)),
            HeaderState::Healthy
        );
        env.stop(&mut cx);
    }

    /// After the server points elsewhere, the open page is `Checking` again
    /// until resources, status and tasks have each answered anew.
    #[test]
    fn checking_again_after_endpoint_change() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        let header = |cx: &TestAppContext| data.read_with(cx, |d, cx| d.header(cx));
        env.answer_all(&mut cx);
        assert_eq!(header(&cx), HeaderState::Healthy);

        env.servers.update(&mut cx, |s, cx| {
            s.bump_endpoint_gen_for_test("s1", cx);
            s.emit_for_test(ServersEvent::Reset("s1".into()), cx);
        });
        assert_eq!(header(&cx), HeaderState::Checking);
        env.servers.update(&mut cx, |s, cx| {
            s.set_resources_for_test("s1", resources("online"), cx);
            s.set_quorum_for_test("s1", None, cx);
        });
        assert_eq!(header(&cx), HeaderState::Checking, "tasks not yet");
        env.servers
            .update(&mut cx, |s, cx| s.set_tasks_for_test("s1", Vec::new(), cx));
        assert_eq!(header(&cx), HeaderState::Healthy);
        env.stop(&mut cx);
    }

    #[test]
    fn unreachable_when_stale() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        let header = |cx: &TestAppContext| data.read_with(cx, |d, cx| d.header(cx));
        env.servers.update(&mut cx, |s, cx| {
            s.edit_state_for_test("s1", |state| state.stale = true, cx)
        });
        assert_eq!(
            header(&cx),
            HeaderState::Unreachable {
                message: String::new()
            },
            "beats Checking"
        );
        let timeout = || ApiError::Timeout {
            host: "127.0.0.1".into(),
        };
        env.apply(PollKind::Resources, Job::Poll(Err(timeout())), &mut cx);
        assert_eq!(
            header(&cx),
            HeaderState::Unreachable {
                message: timeout().message()
            }
        );
        env.stop(&mut cx);
    }

    #[test]
    fn reset_drops_old_answers() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        show(&data, &mut cx);
        data.update(&mut cx, |d, cx| d.set_visible(false, cx));
        assert!(data.read_with(&cx, |d, _| !d.per_node.is_empty()));
        let changed = changes(&data, &mut cx);
        env.servers.update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("s1".into()), cx)
        });
        data.read_with(&cx, |d, _| {
            assert!(d.per_node.is_empty() && d.access.is_empty());
        });
        assert_eq!(*changed.lock().unwrap(), 1);

        env.stop(&mut cx);
    }

    /// ⌘⇧R on a node in flight (key repeat included) sends no duplicate;
    /// it is asked again once, as soon as its answer lands.
    #[test]
    fn refresh_all_reasks_in_flight_after_answer() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        env.gate.hold("/nodes/pve1/disks/zfs");
        let data = env.data(&mut cx);
        data.update(&mut cx, |d, cx| d.set_visible(true, cx));
        wait(&mut cx, "pve1 in flight, pve2 answered", |cx| {
            env.count(0, "/nodes/pve1/disks/zfs") == 1
                && data.read_with(cx, |d, _| d.per_node.contains_key("pve2"))
        });
        let mark = env.mark();
        for _ in 0..3 {
            data.update(&mut cx, |d, cx| d.refresh_all(cx));
        }
        wait(&mut cx, "pve2 asked again", |_| {
            env.count(mark, "/nodes/pve2/tasks?") > 0
        });
        assert_eq!(env.count(0, "/nodes/pve1/"), 3, "no duplicate in flight");
        assert!(!data.read_with(&cx, |d, _| d.per_node.contains_key("pve1")));

        env.gate.release();
        settle(&data, &mut cx);
        advance(&data, 5, &mut cx);
        assert!(env.one_round(mark, "pve1"), "exactly one more round");
        // pve2 was sent by the first refresh and in flight for the next
        // two: sent once more after that answer, not twice.
        for path in ["/disks/zfs", "/disks/list", "/tasks?"] {
            assert_eq!(env.count(mark, &format!("/nodes/pve2{path}")), 2, "{path}");
        }
        env.stop(&mut cx);
    }

    /// The server now points elsewhere: `sync` notices, drops what was
    /// fetched, and an answer to a request sent before is ignored.
    #[test]
    fn new_endpoint_drops_old_answers() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let data = env.data(&mut cx);
        show(&data, &mut cx);
        data.update(&mut cx, |d, cx| d.set_visible(false, cx));
        assert!(data.read_with(&cx, |d, _| !d.per_node.is_empty()));
        env.servers.update(&mut cx, |s, cx| {
            s.bump_endpoint_gen_for_test("s1", cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        data.read_with(&cx, |d, _| {
            assert!(d.per_node.is_empty() && d.access.is_empty());
        });

        // Sent before the next bump, answered after it.
        env.gate.hold("/nodes/pve1/disks/zfs");
        data.update(&mut cx, |d, cx| d.set_visible(true, cx));
        wait(&mut cx, "pve1 in flight, pve2 answered", |cx| {
            env.count(0, "/nodes/pve1/disks/zfs") == 2
                && data.read_with(cx, |d, _| d.per_node.contains_key("pve2"))
        });
        data.update(&mut cx, |d, cx| d.set_visible(false, cx));
        env.servers
            .update(&mut cx, |s, cx| s.bump_endpoint_gen_for_test("s1", cx));
        env.gate.release();
        settle(&data, &mut cx);
        data.read_with(&cx, |d, _| {
            assert!(!d.per_node.contains_key("pve1") && !d.access.contains_key("pve1"));
        });
        env.stop(&mut cx);
    }
}
