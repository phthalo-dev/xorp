//! One guest overview's data: status, addresses, config and snapshots,
//! fetched only while the overview is visible.
//!
//! Each overview owns a [`DetailData`]. While the overview is visible it runs one
//! repeating 1 s timer that asks its [`DetailClock`] what is due and sends
//! each due request on tokio through the server's client; hiding the overview
//! drops the timer, so a hidden overview sends nothing. Answers come back through
//! the entity's weak handle and are kept only if the server still points
//! where it did when they were sent.

use std::time::{Duration, Instant, SystemTime};

use gpui::{Context, Entity, EventEmitter, Subscription, Task};
use proxmox_api::{
    ApiClient, ApiError, GuestConfig, GuestInterface, GuestKind, GuestStatus, PendingEntry,
    Resource, Snapshot, Upid,
};

use crate::guest_addr::{AddrFailure, AddrState, addr_state, config_addrs};
use crate::poll::backoff;
use crate::servers::{Servers, ServersEvent, on_tokio, task_stopped};

/// How often a visible overview asks its clock what is due.
const TICK: Duration = Duration::from_secs(1);
/// How often a visible overview asks for the guest's status.
pub const STATUS_EVERY: Duration = Duration::from_secs(5);
/// How often a visible overview asks for a running guest's addresses.
pub const ADDRS_EVERY: Duration = Duration::from_secs(10);

/// One kind of request an overview makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetailKind {
    /// `status/current`, every [`STATUS_EVERY`].
    Status,
    /// The live addresses (guest agent or LXC `interfaces`), every
    /// [`ADDRS_EVERY`] while the guest runs.
    Addrs,
    /// `config` and `pending`, when wanted.
    Config,
    /// `snapshot`, when wanted.
    Snapshots,
}

impl DetailKind {
    pub const ALL: [DetailKind; 4] = [
        DetailKind::Status,
        DetailKind::Addrs,
        DetailKind::Config,
        DetailKind::Snapshots,
    ];

    /// Its slot in per-kind arrays (`fetched_at`, `errors`).
    pub fn index(self) -> usize {
        self as usize
    }

    /// The wait after a success, for the kinds that repeat.
    fn interval(self) -> Option<Duration> {
        match self {
            DetailKind::Status => Some(STATUS_EVERY),
            DetailKind::Addrs => Some(ADDRS_EVERY),
            DetailKind::Config | DetailKind::Snapshots => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct KindClock {
    /// When it is next due; `None`: not wanted (a loaded section).
    next: Option<Instant>,
    in_flight: bool,
    /// Wanted while in flight: due again as soon as it answers.
    again: bool,
    failures: u32,
}

/// An overview's schedule. Pure; the clock is passed in.
///
/// Status and addresses repeat (addresses only while the guest runs);
/// config and snapshots load only when [`want`](Self::want)ed. Nothing is
/// due while the overview is hidden, one request per kind is in flight at most,
/// and failures back off 5, 10, 20, 30, 30… seconds (never sooner than
/// the kind's own interval).
#[derive(Debug, Clone)]
pub struct DetailClock {
    kinds: [KindClock; 4],
}

impl DetailClock {
    /// Status and addresses due now; config and snapshots not wanted yet.
    pub fn new(now: Instant) -> DetailClock {
        let mut kinds = [KindClock {
            next: None,
            in_flight: false,
            again: false,
            failures: 0,
        }; 4];
        kinds[DetailKind::Status.index()].next = Some(now);
        kinds[DetailKind::Addrs.index()].next = Some(now);
        DetailClock { kinds }
    }

    /// The kinds to send now. None while hidden; addresses only while
    /// `running`.
    pub fn due(&self, now: Instant, visible: bool, running: bool) -> Vec<DetailKind> {
        if !visible {
            return Vec::new();
        }
        DetailKind::ALL
            .into_iter()
            .filter(|&kind| kind != DetailKind::Addrs || running)
            .filter(|&kind| {
                let k = &self.kinds[kind.index()];
                !k.in_flight && k.next.is_some_and(|next| now >= next)
            })
            .collect()
    }

    /// `kind`'s request was sent; it isn't due again until it finishes.
    pub fn started(&mut self, kind: DetailKind) {
        let k = &mut self.kinds[kind.index()];
        k.in_flight = true;
        k.again = false;
    }

    /// `kind`'s request answered. A success schedules the next one (never,
    /// for config and snapshots) and resets the backoff; a failure waits
    /// [`backoff`], but at least the kind's interval (addresses: 10, 10,
    /// 20, 30 s; status: 5, 10, 20, 30 s). Wanted meanwhile: due at once.
    pub fn finished(&mut self, kind: DetailKind, ok: bool, now: Instant) {
        let k = &mut self.kinds[kind.index()];
        k.in_flight = false;
        if ok {
            k.failures = 0;
            k.next = kind.interval().map(|i| now + i);
        } else {
            k.failures = k.failures.saturating_add(1);
            // Never sooner than a healthy repeat: a failing agent isn't
            // asked more often than a working one.
            let wait = kind
                .interval()
                .map_or(backoff(k.failures), |i| i.max(backoff(k.failures)));
            k.next = Some(now + wait);
        }
        if std::mem::take(&mut k.again) {
            k.next = Some(now);
        }
    }

    /// Makes `kind` due now (a section shown, an edit or task, a refresh).
    /// In flight, it is due again once it answers. The backoff count is
    /// kept.
    pub fn want(&mut self, kind: DetailKind, now: Instant) {
        let k = &mut self.kinds[kind.index()];
        if k.in_flight {
            k.again = true;
        } else {
            k.next = Some(k.next.map_or(now, |next| next.min(now)));
        }
    }

    pub fn in_flight(&self, kind: DetailKind) -> bool {
        self.kinds[kind.index()].in_flight
    }

    /// Whether `kind` is wanted and not yet sent.
    pub fn wanted(&self, kind: DetailKind) -> bool {
        let k = &self.kinds[kind.index()];
        k.again || (!k.in_flight && k.next.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailEvent {
    /// Something the overview shows changed: data, an error, staleness,
    /// goneness, or the guest's node.
    Changed,
}

/// One request's answer.
enum Fetched {
    Status(Result<GuestStatus, ApiError>),
    Addrs(Result<Vec<GuestInterface>, ApiError>),
    Config(Result<(GuestConfig, Vec<PendingEntry>), ApiError>),
    Snapshots(Result<(Vec<Snapshot>, Option<String>), ApiError>),
}

impl Fetched {
    fn ok(&self) -> bool {
        match self {
            Fetched::Status(r) => r.is_ok(),
            Fetched::Addrs(r) => r.is_ok(),
            Fetched::Config(r) => r.is_ok(),
            Fetched::Snapshots(r) => r.is_ok(),
        }
    }
}

/// One guest overview's data. Created hidden; the workspace calls
/// [`set_visible`](Self::set_visible) as its overview is shown and hidden.
///
/// The fields are for reading; change them only through the methods.
pub struct DetailData {
    pub server: String,
    pub vmid: u32,
    /// Re-read from the server's resources on each tick and change.
    pub kind: GuestKind,
    /// Where the guest runs now; follows a migration.
    pub node: String,
    pub status: Option<GuestStatus>,
    /// Live addresses: `None` not fetched yet, `Some(Err(_))` the query
    /// failed: refused (403, with Proxmox's text), or anything else (no
    /// agent, agent not answering), which is never an error text.
    pub live: Option<Result<Vec<GuestInterface>, AddrFailure>>,
    pub config: Option<GuestConfig>,
    /// `pending`, fetched with `config`.
    pub pending: Vec<PendingEntry>,
    /// The snapshots and the one the guest runs on.
    pub snapshots: Option<(Vec<Snapshot>, Option<String>)>,
    /// When each kind last answered successfully, by [`DetailKind::index`].
    pub fetched_at: [Option<SystemTime>; 4],
    /// Each kind's failing request's text, by [`DetailKind::index`]. Never
    /// set for `Addrs` (see `live`).
    pub errors: [Option<String>; 4],
    /// A resources list fetched after the overview opened doesn't have it.
    pub gone: bool,
    pub visible: bool,
    servers: Entity<Servers>,
    /// The server isn't up to date (see [`stale`](Self::stale)).
    stale: bool,
    /// The guest's state in the resources list (`running`, `stopped`…).
    resource_status: String,
    /// When `status` last answered, and when a resources list (one not
    /// seen before, by its `resources_seq`) last listed the guest: the
    /// newer says whether it runs. A hidden overview's status grows old while
    /// the tree's list keeps coming.
    status_at: Option<Instant>,
    resources_at: Option<Instant>,
    resources_seen: u64,
    /// The server's `resources_seq` when the overview opened (or the server was
    /// reset): only a later list can make the guest gone.
    opened_seq: u64,
    clock: DetailClock,
    /// The request in flight per kind. Dropping one aborts it.
    requests: [Option<Task<()>>; 4],
    /// The 1 s timer; only while visible.
    timer: Option<Task<()>>,
    /// Kinds to load again once a task of this guest's server ends
    /// ([`Self::reload_when_done`]).
    reload_on_finish: Vec<(Upid, Vec<DetailKind>)>,
    _servers_sub: Subscription,
}

impl EventEmitter<DetailEvent> for DetailData {}

impl DetailData {
    /// Guest `vmid` (`kind`, on `node`, as the row that opened it knew) of
    /// server `server`. Hidden: nothing is fetched until shown.
    pub fn new(
        servers: Entity<Servers>,
        server: String,
        vmid: u32,
        kind: GuestKind,
        node: String,
        cx: &mut Context<Self>,
    ) -> DetailData {
        let sub = cx.subscribe(&servers, |this, _, event, cx| this.on_servers(event, cx));
        let opened_seq = servers
            .read(cx)
            .state(&server)
            .map_or(0, |s| s.resources_seq());
        let mut data = DetailData {
            server,
            vmid,
            kind,
            node,
            status: None,
            live: None,
            config: None,
            pending: Vec::new(),
            snapshots: None,
            fetched_at: [None; 4],
            errors: Default::default(),
            gone: false,
            visible: false,
            servers,
            stale: false,
            resource_status: String::new(),
            status_at: None,
            resources_at: None,
            resources_seen: 0,
            opened_seq,
            clock: DetailClock::new(cx.background_executor().now()),
            requests: Default::default(),
            timer: None,
            reload_on_finish: Vec::new(),
            _servers_sub: sub,
        };
        data.sync(cx);
        data
    }

    /// Shows or hides the overview's data. Shown, it fetches what is due at once and
    /// then every second; hidden, it sends nothing (answers already on the
    /// way are still kept).
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        // Observers learn of it: the Charts section's history follows.
        cx.notify();
        if !visible {
            self.timer = None;
            return;
        }
        self.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |data, cx| data.tick(cx)).is_err() {
                    break;
                }
            }
        }));
        self.tick(cx);
    }

    /// Wants `kind` now: a section first shown, after an edit or a task.
    /// Sent at once if the overview is visible, else when it is shown.
    pub fn want(&mut self, kind: DetailKind, cx: &mut Context<Self>) {
        self.clock.want(kind, cx.background_executor().now());
        self.tick(cx);
    }

    /// Wants `kinds` again once task `upid` (of this overview's server, tracked
    /// by [`Servers`]) ends: a QEMU config edit reloads Config, a snapshot
    /// task Snapshots (a rollback Status and Config too). At once if the
    /// task isn't running (already ended, or not tracked). Either way the
    /// guest's own task answers first, so what is loaded is after it.
    pub fn reload_when_done(&mut self, upid: Upid, kinds: &[DetailKind], cx: &mut Context<Self>) {
        if self.servers.read(cx).task_running(&self.server, &upid) {
            self.reload_on_finish.push((upid, kinds.to_vec()));
        } else {
            self.want_all(kinds, cx);
        }
    }

    fn want_all(&mut self, kinds: &[DetailKind], cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        for &kind in kinds {
            self.clock.want(kind, now);
        }
        self.tick(cx);
    }

    /// ⌘⇧R: everything again, at once.
    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        for kind in DetailKind::ALL {
            self.clock.want(kind, now);
        }
        self.tick(cx);
    }

    /// The server isn't up to date (connecting, disconnected, failing or
    /// removed): what is shown may be old. Never makes the guest `gone`.
    pub fn stale(&self) -> bool {
        self.stale
    }

    /// Tests: `kind` is due to be (or being) fetched again.
    #[cfg(test)]
    pub(crate) fn wanted(&self, kind: DetailKind) -> bool {
        self.clock.wanted(kind)
    }

    /// Tests: the status and live addresses as a poll would leave them.
    #[cfg(test)]
    pub(crate) fn set_for_test(
        &mut self,
        status: Option<GuestStatus>,
        live: Option<Result<Vec<GuestInterface>, AddrFailure>>,
        cx: &mut Context<Self>,
    ) {
        self.status = status;
        self.status_at = Some(cx.background_executor().now());
        self.live = live;
        self.changed(cx);
    }

    /// `kind`'s request is in flight.
    pub fn loading(&self, kind: DetailKind) -> bool {
        self.clock.in_flight(kind)
    }

    /// `kind`'s failing request's text. Always `None` for `Addrs`.
    pub fn error(&self, kind: DetailKind) -> Option<&str> {
        self.errors[kind.index()].as_deref()
    }

    /// The guest runs: by its last status or the resources list,
    /// whichever is newer (the status on a tie, or with no list).
    pub fn running(&self) -> bool {
        let listed_newer = match (self.status_at, self.resources_at) {
            (Some(status), Some(listed)) => listed > status,
            (Some(_), None) => false,
            (None, _) => true,
        };
        let status = match &self.status {
            Some(s) if !listed_newer || self.resource_status.is_empty() => s.status.as_str(),
            _ => self.resource_status.as_str(),
        };
        status == "running"
    }

    /// What the addresses section shows, from the live addresses and (if
    /// loaded) the config's static ones. Before the first status a QEMU
    /// guest's agent is assumed on, so nothing flashes "no agent".
    pub fn addrs(&self) -> AddrState {
        let config = self
            .config
            .as_ref()
            .map(|c| config_addrs(self.kind, &c.entries))
            .unwrap_or_default();
        let agent = self.status.as_ref().is_none_or(|s| s.agent);
        addr_state(
            self.kind,
            self.running(),
            agent,
            self.live.as_ref(),
            &config,
        )
    }

    /// Whether addresses can be asked for: running, and for QEMU with the
    /// agent on (known only once a status answered).
    fn addrs_fetchable(&self) -> bool {
        self.running()
            && match self.kind {
                GuestKind::Lxc => true,
                GuestKind::Qemu => self.status.as_ref().is_some_and(|s| s.agent),
            }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(DetailEvent::Changed);
        cx.notify();
    }

    fn on_servers(&mut self, event: &ServersEvent, cx: &mut Context<Self>) {
        match event {
            ServersEvent::Reset(id) if *id == self.server => self.reset(cx),
            ServersEvent::Changed(id) if *id == self.server => self.resync(cx),
            ServersEvent::TaskFinished { server, upid, .. } if *server == self.server => {
                let mut kinds = Vec::new();
                self.reload_on_finish.retain(|(u, k)| {
                    if u == upid {
                        kinds.extend_from_slice(k);
                        false
                    } else {
                        true
                    }
                });
                if !kinds.is_empty() {
                    self.want_all(&kinds, cx);
                }
            }
            _ => {}
        }
    }

    /// The server was removed or now points elsewhere: drop what was
    /// fetched and what is in flight, and start over (wanted sections are
    /// wanted again).
    fn reset(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let mut clock = DetailClock::new(now);
        for kind in [DetailKind::Config, DetailKind::Snapshots] {
            let had = match kind {
                DetailKind::Config => self.config.is_some(),
                _ => self.snapshots.is_some(),
            };
            if had || self.clock.wanted(kind) || self.clock.in_flight(kind) {
                clock.want(kind, now);
            }
        }
        self.clock = clock;
        self.requests = Default::default();
        // The old endpoint's tasks never report again.
        self.reload_on_finish.clear();
        self.status = None;
        self.status_at = None;
        self.live = None;
        self.config = None;
        self.pending.clear();
        self.snapshots = None;
        self.fetched_at = [None; 4];
        self.errors = Default::default();
        self.gone = false;
        self.opened_seq = self
            .servers
            .read(cx)
            .state(&self.server)
            .map_or(0, |s| s.resources_seq());
        self.sync(cx);
        self.changed(cx);
        self.tick(cx);
    }

    /// Re-reads the server: staleness, and the guest's kind, node, state
    /// and goneness from its resources. Whether anything changed.
    fn sync(&mut self, cx: &mut Context<Self>) -> bool {
        let now = cx.background_executor().now();
        let was_running = self.running();
        let servers = self.servers.read(cx);
        let before = (
            self.stale,
            self.gone,
            self.kind,
            self.node.clone(),
            self.resource_status.clone(),
        );
        match servers.state(&self.server) {
            None => self.stale = true,
            Some(state) => {
                self.stale = state.halted() || state.stale || state.error().is_some();
                let guest = state.resources.iter().find_map(|r| match r {
                    Resource::Guest {
                        vmid,
                        kind,
                        node,
                        status,
                        ..
                    } if *vmid == self.vmid => Some((*kind, node, status)),
                    _ => None,
                });
                match guest {
                    Some((kind, node, status)) => {
                        if state.resources_seq() != self.resources_seen {
                            self.resources_seen = state.resources_seq();
                            self.resources_at = Some(now);
                        }
                        self.gone = false;
                        self.kind = kind;
                        node.clone_into(&mut self.node);
                        status.clone_into(&mut self.resource_status);
                    }
                    // Only a list fetched since the overview opened says so.
                    None if state.resources_seq() > self.opened_seq => self.gone = true,
                    None => {}
                }
            }
        }
        before
            != (
                self.stale,
                self.gone,
                self.kind,
                self.node.clone(),
                self.resource_status.clone(),
            )
            || self.running() != was_running
    }

    /// [`Self::sync`], telling the view if anything changed.
    fn resync(&mut self, cx: &mut Context<Self>) {
        if self.sync(cx) {
            self.changed(cx);
        }
    }

    /// Re-reads the server and sends what is due (if visible).
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.resync(cx);
        // An overview made early doesn't know its guest's node until the server's
        // resources arrive: nothing to ask until then.
        if !self.visible || self.gone || self.node.is_empty() {
            return;
        }
        let Some((client, endpoint_gen)) = self.servers.read(cx).client_for(&self.server) else {
            return;
        };
        let now = cx.background_executor().now();
        for kind in self.clock.due(now, true, self.addrs_fetchable()) {
            self.clock.started(kind);
            let node = self.node.clone();
            let work = fetch(client.clone(), kind, node.clone(), self.kind, self.vmid);
            let task = cx.spawn(async move |this, cx| {
                let fetched = work.await;
                let _ = this.update(cx, |data, cx| {
                    data.on_fetched(kind, endpoint_gen, &node, fetched, cx)
                });
            });
            self.requests[kind.index()] = Some(task);
        }
    }

    fn on_fetched(
        &mut self,
        kind: DetailKind,
        endpoint_gen: u64,
        node: &str,
        fetched: Fetched,
        cx: &mut Context<Self>,
    ) {
        self.requests[kind.index()] = None;
        let now = cx.background_executor().now();
        self.clock.finished(kind, fetched.ok(), now);
        let current = self
            .servers
            .read(cx)
            .state(&self.server)
            .map(|s| s.endpoint_gen());
        if current != Some(endpoint_gen) {
            // For a server that was removed or now points elsewhere.
            return;
        }
        if node != self.node {
            // From the node the guest has left: ask where it is now.
            self.clock.want(kind, now);
            self.tick(cx);
            return;
        }
        if matches!(fetched, Fetched::Status(Ok(_))) {
            self.status_at = Some(now);
        }
        if self.apply(fetched, SystemTime::now()) {
            self.changed(cx);
        }
        if kind == DetailKind::Status {
            // A first status may make addresses fetchable (QEMU agent on).
            self.tick(cx);
        }
    }

    /// Stores one answer at `wall`. Whether anything shown changed.
    fn apply(&mut self, fetched: Fetched, wall: SystemTime) -> bool {
        let mut changed = false;
        let ok = |kind: DetailKind, this: &mut Self| {
            this.fetched_at[kind.index()] = Some(wall);
            replace(&mut this.errors[kind.index()], None)
        };
        let fail = |kind: DetailKind, e: ApiError, this: &mut Self| {
            replace(&mut this.errors[kind.index()], Some(e.message()))
        };
        match fetched {
            Fetched::Status(Ok(status)) => {
                changed |= ok(DetailKind::Status, self);
                changed |= replace(&mut self.status, Some(status));
            }
            Fetched::Status(Err(e)) => changed |= fail(DetailKind::Status, e, self),
            Fetched::Addrs(Ok(ifaces)) => {
                ok(DetailKind::Addrs, self);
                changed |= replace(&mut self.live, Some(Ok(ifaces)));
            }
            // No agent, or it didn't answer: shown as such, never as an
            // error or a notice. A refusal says which permission.
            Fetched::Addrs(Err(e)) => {
                changed |= replace(&mut self.live, Some(Err(AddrFailure::of(&e))))
            }
            Fetched::Config(Ok((config, pending))) => {
                changed |= ok(DetailKind::Config, self);
                changed |= replace(&mut self.config, Some(config));
                changed |= replace(&mut self.pending, pending);
            }
            Fetched::Config(Err(e)) => changed |= fail(DetailKind::Config, e, self),
            Fetched::Snapshots(Ok(snapshots)) => {
                changed |= ok(DetailKind::Snapshots, self);
                changed |= replace(&mut self.snapshots, Some(snapshots));
            }
            Fetched::Snapshots(Err(e)) => changed |= fail(DetailKind::Snapshots, e, self),
        }
        changed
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

/// Runs one detail request on tokio.
fn fetch(
    client: ApiClient,
    kind: DetailKind,
    node: String,
    guest: GuestKind,
    vmid: u32,
) -> impl Future<Output = Fetched> {
    let host = client.host().to_owned();
    let work = on_tokio(async move {
        match kind {
            DetailKind::Status => Fetched::Status(client.guest_status(&node, guest, vmid).await),
            DetailKind::Addrs => Fetched::Addrs(client.guest_interfaces(&node, guest, vmid).await),
            DetailKind::Config => {
                Fetched::Config(match client.guest_config(&node, guest, vmid).await {
                    Ok(config) => client
                        .guest_pending(&node, guest, vmid)
                        .await
                        .map(|pending| (config, pending)),
                    Err(e) => Err(e),
                })
            }
            DetailKind::Snapshots => Fetched::Snapshots(client.snapshots(&node, guest, vmid).await),
        }
    });
    async move {
        work.await.unwrap_or_else(|| {
            let e = task_stopped(host);
            match kind {
                DetailKind::Status => Fetched::Status(Err(e)),
                DetailKind::Addrs => Fetched::Addrs(Err(e)),
                DetailKind::Config => Fetched::Config(Err(e)),
                DetailKind::Snapshots => Fetched::Snapshots(Err(e)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashSet};
    use std::sync::{Arc, Mutex};

    use gpui::{AppContext, TestAppContext};
    use proxmox_api::test_support::{
        HttpRequest, HttpServer, Reply, ok, reply, self_signed, serve_http,
    };
    use proxmox_api::tls::Fingerprint;
    use proxmox_api::{MemorySecrets, Resource, SecretStore};

    use super::*;
    use crate::poll::PollKind;
    use crate::runtime;
    use crate::servers::ServersEvent;
    use crate::servers::TaskOutcome;
    use crate::settings::{ServerConfig, Settings};
    use proxmox_api::Upid;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    /// Steps `clock` a second at a time over `0..span` seconds as the overview's
    /// timer would, every request answering at once with `ok(kind)`. How
    /// many times each kind was sent.
    fn run(
        clock: &mut DetailClock,
        t0: Instant,
        span: u64,
        visible: bool,
        running: bool,
        mut ok: impl FnMut(DetailKind) -> bool,
    ) -> [usize; 4] {
        let mut sent = [0; 4];
        for s in 0..span {
            let now = t0 + secs(s);
            for kind in clock.due(now, visible, running) {
                clock.started(kind);
                sent[kind.index()] += 1;
                clock.finished(kind, ok(kind), now);
            }
        }
        sent
    }

    #[test]
    fn hidden_tab_never_due() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        clock.want(DetailKind::Config, t0);
        clock.want(DetailKind::Snapshots, t0);
        for s in 0..=120 {
            for running in [true, false] {
                assert!(clock.due(t0 + secs(s), false, running).is_empty(), "{s} s");
            }
        }
        // Still wanted once shown.
        let due = clock.due(t0 + secs(121), true, true);
        assert!(due.contains(&DetailKind::Config) && due.contains(&DetailKind::Snapshots));
    }

    #[test]
    fn visible_running_cadence() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        let sent = run(&mut clock, t0, 30, true, true, |_| true);
        // Status at 0, 5, … 25; addresses at 0, 10, 20.
        assert_eq!(sent[DetailKind::Status.index()], 6);
        assert_eq!(sent[DetailKind::Addrs.index()], 3);
        assert_eq!(sent[DetailKind::Config.index()], 0);
        assert_eq!(sent[DetailKind::Snapshots.index()], 0);
    }

    #[test]
    fn stopped_skips_addrs() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        let sent = run(&mut clock, t0, 30, true, false, |_| true);
        assert_eq!(sent[DetailKind::Status.index()], 6);
        assert_eq!(sent[DetailKind::Addrs.index()], 0);
        // It starts: addresses are due at once.
        assert!(
            clock
                .due(t0 + secs(30), true, true)
                .contains(&DetailKind::Addrs)
        );
    }

    #[test]
    fn config_only_when_wanted() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        let sent = run(&mut clock, t0, 60, true, true, |_| true);
        assert_eq!(sent[DetailKind::Config.index()], 0);
        assert_eq!(sent[DetailKind::Snapshots.index()], 0);

        let t1 = t0 + secs(60);
        clock.want(DetailKind::Config, t1);
        let due = clock.due(t1, true, true);
        assert!(due.contains(&DetailKind::Config));
        assert!(!due.contains(&DetailKind::Snapshots));
        let sent = run(&mut clock, t1, 120, true, true, |_| true);
        assert_eq!(sent[DetailKind::Config.index()], 1, "once per want");
        assert_eq!(sent[DetailKind::Snapshots.index()], 0);

        // A failed load is tried again, backing off, until it succeeds.
        let t2 = t1 + secs(120);
        clock.want(DetailKind::Snapshots, t2);
        let mut fails = 2;
        let sent = run(&mut clock, t2, 120, true, true, |k| {
            if k == DetailKind::Snapshots && fails > 0 {
                fails -= 1;
                false
            } else {
                true
            }
        });
        assert_eq!(sent[DetailKind::Snapshots.index()], 3);
    }

    /// When `kind` is sent over 200 s if every request fails, as seconds,
    /// up to the 5th attempt.
    fn failing_attempts(clock: &mut DetailClock, t0: Instant, kind: DetailKind) -> Vec<u64> {
        let mut attempts = Vec::new();
        for s in 0..200 {
            let now = t0 + secs(s);
            if clock.due(now, true, true).contains(&kind) {
                clock.started(kind);
                attempts.push(s);
                clock.finished(kind, false, now);
            }
            if attempts.len() == 5 {
                break;
            }
        }
        attempts
    }

    /// Review Focus #1: a guest agent that keeps failing is never asked
    /// more often than a healthy one (10 s), and less and less often:
    /// 10, 10, 20, then 30 s apart.
    #[test]
    fn agent_failure_backs_off() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        let a = DetailKind::Addrs;
        let attempts = failing_attempts(&mut clock, t0, a);
        assert_eq!(attempts, vec![0, 10, 20, 40, 70]);
        let gaps: Vec<u64> = attempts.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().all(|&g| g >= 10), "never faster than healthy");
        assert!(gaps[3] >= 30, "after 4 failures the next is ≥ 30 s later");

        // A success resets it to the 10 s cadence.
        let now = t0 + secs(70);
        clock.started(a);
        clock.finished(a, true, now);
        assert!(!clock.due(now + secs(9), true, true).contains(&a));
        assert!(clock.due(now + secs(10), true, true).contains(&a));
    }

    /// A failing status backs off 5, 10, 20, 30 s: its own interval is
    /// the first wait.
    #[test]
    fn status_failure_backs_off() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        let attempts = failing_attempts(&mut clock, t0, DetailKind::Status);
        assert_eq!(attempts, vec![0, 5, 15, 35, 65]);
    }

    #[test]
    fn in_flight_blocks_same_kind() {
        let t0 = Instant::now();
        let mut clock = DetailClock::new(t0);
        clock.started(DetailKind::Status);
        assert!(clock.in_flight(DetailKind::Status));
        for s in 0..60 {
            assert!(
                !clock
                    .due(t0 + secs(s), true, true)
                    .contains(&DetailKind::Status)
            );
        }
        // Other kinds are not held up.
        assert!(clock.due(t0, true, true).contains(&DetailKind::Addrs));

        // Wanting a kind in flight doesn't send a second; it is due again
        // once the first answers (that answer may predate the want).
        clock.want(DetailKind::Config, t0);
        clock.started(DetailKind::Config);
        clock.want(DetailKind::Config, t0 + secs(1));
        assert!(
            !clock
                .due(t0 + secs(2), true, true)
                .contains(&DetailKind::Config)
        );
        clock.finished(DetailKind::Config, true, t0 + secs(3));
        assert!(
            clock
                .due(t0 + secs(3), true, true)
                .contains(&DetailKind::Config)
        );
    }

    // ---- against Servers and the canned server -----------------------------

    /// What the canned Proxmox answers.
    struct Canned {
        /// `/cluster/resources`'s body.
        resources: String,
        /// LXC `interfaces` answers 500.
        agent_fails: bool,
        /// LXC `interfaces` answers 403 with Proxmox's reason.
        agent_forbidden: bool,
        /// Every guest request to this node answers 500.
        failing_node: Option<String>,
    }

    fn guests_json(vmids: &[u32]) -> String {
        let guests: Vec<String> = vmids
            .iter()
            .map(|v| {
                format!(
                    r#"{{"id":"lxc/{v}","type":"lxc","node":"pve1","vmid":{v},"name":"g{v}","status":"running","template":0}}"#
                )
            })
            .collect();
        format!(r#"{{"data":[{}]}}"#, guests.join(","))
    }

    fn guests(vmids: &[u32]) -> Vec<Resource> {
        vmids
            .iter()
            .map(|&vmid| Resource::Guest {
                kind: GuestKind::Lxc,
                vmid,
                node: "pve1".into(),
                name: Some(format!("g{vmid}")),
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
            })
            .collect()
    }

    fn answer(canned: &Mutex<Canned>, r: &HttpRequest) -> Reply {
        let canned = canned.lock().unwrap();
        let path = r.target.split('?').next().unwrap_or_default();
        if let Some(node) = &canned.failing_node
            && path.contains(&format!("/nodes/{node}/"))
        {
            reply("500 Internal Server Error", r#"{"data":null}"#)
        } else if path.ends_with("/version") {
            ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
        } else if path.ends_with("/cluster/status") || path.ends_with("/cluster/tasks") {
            ok(r#"{"data":[]}"#)
        } else if path.ends_with("/cluster/resources") {
            ok(&canned.resources)
        } else if path.ends_with("/status/current") {
            ok(r#"{"data":{"status":"running","uptime":60,"cpus":2}}"#)
        } else if path.ends_with("/interfaces") {
            if canned.agent_forbidden {
                reply(
                    "403 Permission check failed (/vms/101, VM.Audit)",
                    r#"{"data":null}"#,
                )
            } else if canned.agent_fails {
                reply("500 Internal Server Error", r#"{"data":null}"#)
            } else {
                ok(r#"{"data":[{"name":"eth0","inet":"192.168.1.40/24"}]}"#)
            }
        } else if path.ends_with("/config") {
            ok(r#"{"data":{"digest":"abc","hostname":"g","net0":"name=eth0,ip=10.0.0.5/24"}}"#)
        } else if path.ends_with("/pending") {
            ok(r#"{"data":[{"key":"memory","value":512,"pending":1024}]}"#)
        } else if path.ends_with("/snapshot") {
            ok(
                r#"{"data":[{"name":"before","snaptime":1700000000,"description":""},{"name":"current","parent":"before"}]}"#,
            )
        } else {
            reply("404 Not Found", r#"{"data":null}"#)
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        server: HttpServer,
        canned: Arc<Mutex<Canned>>,
        servers: Entity<Servers>,
        config: ServerConfig,
    }

    /// Server `s1` pinned to a canned server on 127.0.0.1, with a client
    /// and `vmids` as its guests (all LXC on `pve1`, running).
    fn env(vmids: &[u32], cx: &mut TestAppContext) -> Env {
        let leaf = self_signed(&["pve.test"]);
        let canned = Arc::new(Mutex::new(Canned {
            resources: guests_json(vmids),
            agent_fails: false,
            agent_forbidden: false,
            failing_node: None,
        }));
        let handler_canned = canned.clone();
        let server =
            runtime::tokio().block_on(serve_http(&leaf, move |r| answer(&handler_canned, r)));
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
        settings.upsert_server(config.clone());
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        servers.update(cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test("s1", guests(vmids), cx);
        });
        Env {
            _dir: dir,
            server,
            canned,
            servers,
            config,
        }
    }

    impl Env {
        fn tab(&self, vmid: u32, cx: &mut TestAppContext) -> Entity<DetailData> {
            let servers = self.servers.clone();
            cx.new(|cx| {
                DetailData::new(
                    servers,
                    "s1".into(),
                    vmid,
                    GuestKind::Lxc,
                    "pve1".into(),
                    cx,
                )
            })
        }

        /// The guest requests the canned server saw from `from` on, as
        /// (vmid, last path segment).
        fn guest_requests(&self, from: usize) -> Vec<(String, String)> {
            self.server.requests()[from..]
                .iter()
                .filter_map(|r| {
                    let path = r.target.split('?').next()?;
                    let rest = path.split("/nodes/").nth(1)?;
                    let segs: Vec<&str> = rest.split('/').collect();
                    Some((segs.get(2)?.to_string(), segs.last()?.to_string()))
                })
                .collect()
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

    /// Waits until none of `tabs` has a request in flight.
    fn settle(tabs: &[Entity<DetailData>], cx: &mut TestAppContext) {
        wait(cx, "requests to answer", |cx| {
            tabs.iter()
                .all(|t| t.read_with(cx, |d, _| DetailKind::ALL.iter().all(|&k| !d.loading(k))))
        });
    }

    /// Moves the fake clock on `n` seconds, a second at a time, letting
    /// each tick's requests answer.
    fn advance(tabs: &[Entity<DetailData>], n: u64, cx: &mut TestAppContext) {
        for _ in 0..n {
            cx.executor().advance_clock(secs(1));
            settle(tabs, cx);
        }
    }

    /// Review Focus #4: ten tabs open, one visible: only that guest is
    /// asked about, at the visible cadence.
    #[test]
    fn ten_tabs_one_visible_polls_one() {
        let mut cx = TestAppContext::single();
        let vmids: Vec<u32> = (101..=110).collect();
        let env = env(&vmids, &mut cx);
        let tabs: Vec<_> = vmids.iter().map(|&v| env.tab(v, &mut cx)).collect();
        tabs[0].update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tabs, &mut cx);
        advance(&tabs, 12, &mut cx);

        let seen = env.guest_requests(0);
        let asked: HashSet<&str> = seen.iter().map(|(v, _)| v.as_str()).collect();
        assert_eq!(asked, HashSet::from(["101"]), "{seen:?}");
        let count = |what: &str| seen.iter().filter(|(_, p)| p == what).count();
        // Status at 0, 5, 10; addresses at 0, 10.
        assert_eq!(count("current"), 3, "{seen:?}");
        assert_eq!(count("interfaces"), 2, "{seen:?}");
        tabs[0].read_with(&cx, |d, _| {
            assert_eq!(d.status.as_ref().unwrap().status, "running");
            assert!(matches!(&d.live, Some(Ok(ifaces)) if ifaces.len() == 1));
            assert!(d.fetched_at[DetailKind::Status.index()].is_some());
            assert!(!d.gone && !d.stale());
        });
        tabs[1].read_with(&cx, |d, _| assert!(d.status.is_none() && d.live.is_none()));
        env.stop(&mut cx);
    }

    #[test]
    fn switching_visibility_moves_polling() {
        let mut cx = TestAppContext::single();
        let env = env(&[101, 102], &mut cx);
        let a = env.tab(101, &mut cx);
        let b = env.tab(102, &mut cx);
        let tabs = [a.clone(), b.clone()];
        a.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tabs, &mut cx);
        advance(&tabs, 6, &mut cx);
        let before = env.guest_requests(0);
        assert!(!before.is_empty());
        assert!(before.iter().all(|(v, _)| v == "101"), "{before:?}");

        let mark = env.server.requests().len();
        a.update(&mut cx, |d, cx| d.set_visible(false, cx));
        b.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tabs, &mut cx);
        advance(&tabs, 12, &mut cx);
        let after = env.guest_requests(mark);
        assert!(!after.is_empty());
        assert!(after.iter().all(|(v, _)| v == "102"), "{after:?}");
        env.stop(&mut cx);
    }

    /// A guest missing from a resources list fetched after the overview opened
    /// is gone; one only missing because the server is unreachable is
    /// stale, not gone.
    #[test]
    fn gone_guest_marks_gone() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        let tab = env.tab(101, &mut cx);
        let state = |cx: &mut TestAppContext| tab.read_with(cx, |d, _| (d.gone, d.stale()));
        assert_eq!(state(&mut cx), (false, false));

        // Disconnected: stale, never gone.
        env.servers.update(&mut cx, |s, cx| {
            s.edit_state_for_test("s1", |st| st.client = None, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        assert_eq!(state(&mut cx), (false, true));

        // Reconnected, and the server no longer lists it.
        env.canned.lock().unwrap().resources = guests_json(&[]);
        env.servers.update(&mut cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.poll_now("s1", PollKind::Status, cx);
        });
        let opened = env
            .servers
            .read_with(&cx, |s, _| s.state("s1").unwrap().resources_seq());
        wait(&mut cx, "a fresh resources list", |cx| {
            cx.executor().advance_clock(secs(1));
            env.servers
                .read_with(cx, |s, _| s.state("s1").unwrap().resources_seq() > opened)
        });
        cx.run_until_parked();
        assert_eq!(state(&mut cx), (true, false));
        env.stop(&mut cx);
    }

    /// The guest agent failing is recorded quietly: no error text, no
    /// server event.
    #[test]
    fn agent_error_is_quiet() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        env.canned.lock().unwrap().agent_fails = true;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&env.servers, move |_, e: &ServersEvent, _| {
                sink.lock().unwrap().push(e.clone())
            })
            .detach()
        });
        let tab = env.tab(101, &mut cx);
        let changed = Arc::new(Mutex::new(0));
        let count = changed.clone();
        cx.update(|cx| {
            cx.subscribe(&tab, move |_, _: &DetailEvent, _| {
                *count.lock().unwrap() += 1
            })
            .detach()
        });
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(std::slice::from_ref(&tab), &mut cx);
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.live, Some(Err(AddrFailure::NoAgent)));
            assert_eq!(d.error(DetailKind::Addrs), None);
            assert!(d.status.is_some());
        });
        assert!(*changed.lock().unwrap() > 0);
        assert_eq!(*seen.lock().unwrap(), Vec::<ServersEvent>::new());
        env.stop(&mut cx);
    }

    /// I2: a refused address query is kept as a refusal with Proxmox's
    /// text, not as no agent; still no error text and no server event.
    #[test]
    fn forbidden_addrs_keep_the_permission() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        env.canned.lock().unwrap().agent_forbidden = true;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&env.servers, move |_, e: &ServersEvent, _| {
                sink.lock().unwrap().push(e.clone())
            })
            .detach()
        });
        let tab = env.tab(101, &mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(std::slice::from_ref(&tab), &mut cx);
        tab.read_with(&cx, |d, _| {
            let Some(Err(AddrFailure::Forbidden(text))) = &d.live else {
                panic!("not a refusal: {:?}", d.live);
            };
            assert!(text.contains("Permission check failed (/vms/101, VM.Audit)"));
            assert_eq!(d.addrs(), AddrState::Forbidden(text.clone()));
            assert_eq!(d.error(DetailKind::Addrs), None);
        });
        assert_eq!(*seen.lock().unwrap(), Vec::<ServersEvent>::new());
        env.stop(&mut cx);
    }

    /// Config (with pending) and snapshots load once when wanted, then not
    /// again until wanted; refresh asks for everything.
    #[test]
    fn wanted_sections_load_once() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        let tab = env.tab(101, &mut cx);
        let tabs = [tab.clone()];
        tab.update(&mut cx, |d, cx| {
            d.set_visible(true, cx);
            d.want(DetailKind::Config, cx);
            d.want(DetailKind::Snapshots, cx);
        });
        settle(&tabs, &mut cx);
        advance(&tabs, 12, &mut cx);
        let count = |env: &Env, what: &str| {
            env.guest_requests(0)
                .iter()
                .filter(|(_, p)| p == what)
                .count()
        };
        assert_eq!(count(&env, "config"), 1);
        assert_eq!(count(&env, "pending"), 1);
        assert_eq!(count(&env, "snapshot"), 1);
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.config.as_ref().unwrap().digest, "abc");
            assert_eq!(d.pending.len(), 1);
            let (snaps, current) = d.snapshots.as_ref().unwrap();
            assert_eq!(snaps.len(), 1);
            assert_eq!(current.as_deref(), Some("before"));
        });
        let status_before = count(&env, "current");
        tab.update(&mut cx, |d, cx| d.refresh_all(cx));
        settle(&tabs, &mut cx);
        assert_eq!(count(&env, "config"), 2);
        assert_eq!(count(&env, "snapshot"), 2);
        assert_eq!(count(&env, "current"), status_before + 1);
        env.stop(&mut cx);
    }

    /// The guest migrates while requests to its old node are out: their
    /// answers (here failures) are dropped, and the new node is asked.
    #[test]
    fn answers_from_the_old_node_are_dropped() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        env.canned.lock().unwrap().failing_node = Some("pve1".into());
        let tab = env.tab(101, &mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        // Sent to pve1; migrated before the answers are taken.
        env.servers.update(&mut cx, |s, cx| {
            let mut moved = guests(&[101]);
            if let Resource::Guest { node, .. } = &mut moved[0] {
                *node = "pve2".into();
            }
            s.set_resources_for_test("s1", moved, cx);
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
        });
        settle(std::slice::from_ref(&tab), &mut cx);
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.node, "pve2");
            for kind in DetailKind::ALL {
                assert_eq!(d.error(kind), None, "{kind:?}");
            }
            assert_ne!(
                d.live,
                Some(Err(AddrFailure::NoAgent)),
                "the old node's failure isn't kept"
            );
        });
        let seen = env.guest_requests(0);
        assert!(
            seen.iter().any(|(_, p)| p == "current")
                && env
                    .server
                    .requests()
                    .iter()
                    .any(|r| r.target.contains("/nodes/pve2/lxc/101/status/current")),
            "the new node is asked at once: {seen:?}"
        );
        tab.read_with(&cx, |d, _| assert!(d.status.is_some()));
        env.stop(&mut cx);
    }

    /// The server pointed elsewhere: what the overview showed is dropped.
    #[test]
    fn endpoint_change_clears_data() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        let tab = env.tab(101, &mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(std::slice::from_ref(&tab), &mut cx);
        assert!(tab.read_with(&cx, |d, _| d.status.is_some()));
        let mut moved = env.config.clone();
        moved.port = moved.port.wrapping_add(1).max(1);
        env.servers
            .update(&mut cx, |s, cx| s.update(moved, None, cx));
        cx.run_until_parked();
        tab.read_with(&cx, |d, _| {
            assert!(d.status.is_none() && d.live.is_none());
            assert!(!d.gone && d.stale());
        });
        env.stop(&mut cx);
    }

    /// Ruling C: kinds wanted again when a tracked task ends; at once if
    /// it already did; another task's end, or another server's, does
    /// nothing.
    #[test]
    fn reloads_when_its_task_finishes() {
        let mut cx = TestAppContext::single();
        let env = env(&[101], &mut cx);
        let tab = env.tab(101, &mut cx);
        let tabs = [tab.clone()];
        tab.update(&mut cx, |d, cx| {
            d.set_visible(true, cx);
            d.want(DetailKind::Config, cx);
        });
        settle(&tabs, &mut cx);
        let configs = |env: &Env| {
            env.guest_requests(0)
                .iter()
                .filter(|(_, p)| p == "config")
                .count()
        };
        assert_eq!(configs(&env), 1);
        let upid = Upid("UPID:pve1:1:2:3:qmconfig:101:root@pam:".into());
        let other = Upid("UPID:pve1:1:2:4:qmstart:101:root@pam:".into());
        env.servers.update(&mut cx, |s, cx| {
            s.edit_state_for_test(
                "s1",
                |state| {
                    let now = Instant::now();
                    state.track("pve1", upid.clone(), Some(101), SystemTime::now(), now);
                    state.track("pve1", other.clone(), Some(101), SystemTime::now(), now);
                },
                cx,
            )
        });
        tab.update(&mut cx, |d, cx| {
            d.reload_when_done(upid.clone(), &[DetailKind::Config], cx)
        });
        settle(&tabs, &mut cx);
        assert_eq!(configs(&env), 1, "not before the task ends");
        let finished = |server: &str, upid: &Upid| ServersEvent::TaskFinished {
            server: server.into(),
            upid: upid.clone(),
            outcome: TaskOutcome::Ok,
        };
        env.servers.update(&mut cx, |s, cx| {
            s.emit_for_test(finished("s1", &other), cx);
            s.emit_for_test(finished("s2", &upid), cx);
        });
        settle(&tabs, &mut cx);
        assert_eq!(configs(&env), 1, "another task, another server");
        env.servers
            .update(&mut cx, |s, cx| s.emit_for_test(finished("s1", &upid), cx));
        settle(&tabs, &mut cx);
        assert_eq!(configs(&env), 2);
        // Once only.
        env.servers
            .update(&mut cx, |s, cx| s.emit_for_test(finished("s1", &upid), cx));
        settle(&tabs, &mut cx);
        assert_eq!(configs(&env), 2);
        // A task not (or no longer) running: at once.
        let gone = Upid("UPID:pve1:1:2:5:qmconfig:101:root@pam:".into());
        tab.update(&mut cx, |d, cx| {
            d.reload_when_done(gone, &[DetailKind::Config], cx)
        });
        settle(&tabs, &mut cx);
        assert_eq!(configs(&env), 3);
        env.stop(&mut cx);
    }
}
