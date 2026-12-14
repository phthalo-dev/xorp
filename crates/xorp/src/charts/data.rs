//! History for the charts: RRD series per range, fetched only while the
//! overview that shows them is visible.
//!
//! [`HistoryClock`] is the pure schedule: which (source, range) pairs are
//! due. [`NodeData`] is a node overview's data: the node's and its active
//! storage pools' history, each pool's content, and network counter samples
//! for per-guest rates. [`GuestHistory`] is one guest's history, for the
//! Charts section of a guest overview.
//!
//! Like the guest overview (`guest_detail::data`), each entity runs a 1 s
//! timer only while visible; hiding drops the timer, so a hidden overview sends
//! nothing. Answers are kept only if the server still points where it did
//! when they were sent, and only for the node they were asked of. An answer
//! is cached under the range it was asked for: one for a range no longer
//! selected is kept, but tells no one (nothing drawn changed).

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Entity, EventEmitter, Subscription, Task};
use proxmox_api::{
    ApiClient, ApiError, GuestKind, GuestRrdRow, NodeRrdRow, Resource, StorageRrdRow,
    StorageVolume, Timeframe,
};

use crate::charts::usage::NetSample;
use crate::poll::backoff;
use crate::servers::{ServerState, Servers, ServersEvent, on_tokio, task_stopped};

/// How often a visible overview asks its clock what is due.
const TICK: Duration = Duration::from_secs(1);

/// How often a visible overview reloads `tf`'s history: hour 60 s, day 5 min,
/// week, month and year 30 min.
/// How long equal counters count as the same net sample.
const NET_SAME_SAMPLE_WINDOW: Duration = Duration::from_secs(15);

pub fn history_interval(tf: Timeframe) -> Duration {
    match tf {
        Timeframe::Hour => Duration::from_secs(60),
        Timeframe::Day => Duration::from_secs(5 * 60),
        Timeframe::Week | Timeframe::Month | Timeframe::Year => Duration::from_secs(30 * 60),
    }
}

/// Where a series comes from. The node is the owner's (a node overview's node,
/// or the node a guest runs on).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistorySource {
    /// `/nodes/{node}/rrddata`.
    Node,
    /// `/nodes/{node}/storage/{storage}/rrddata`, and its `content` with it.
    Storage(String),
    /// `/nodes/{node}/{qemu|lxc}/{vmid}/rrddata`.
    Guest { kind: GuestKind, vmid: u32 },
}

// `GuestKind` isn't `Hash`.
impl Hash for HistorySource {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            HistorySource::Node => 0u8.hash(state),
            HistorySource::Storage(storage) => {
                1u8.hash(state);
                storage.hash(state);
            }
            HistorySource::Guest { kind, vmid } => {
                2u8.hash(state);
                kind.path().hash(state);
                vmid.hash(state);
            }
        }
    }
}

/// One series request: its source and range.
pub type HistoryKey = (HistorySource, Timeframe);

/// One answered series, sorted by time; missing values are gaps (`None`).
#[derive(Debug, Clone, PartialEq)]
pub enum RrdRows {
    Node(Vec<NodeRrdRow>),
    Storage(Vec<StorageRrdRow>),
    Guest(Vec<GuestRrdRow>),
}

impl RrdRows {
    pub fn is_empty(&self) -> bool {
        match self {
            RrdRows::Node(rows) => rows.is_empty(),
            RrdRows::Storage(rows) => rows.is_empty(),
            RrdRows::Guest(rows) => rows.is_empty(),
        }
    }

    pub fn node(&self) -> Option<&[NodeRrdRow]> {
        match self {
            RrdRows::Node(rows) => Some(rows),
            _ => None,
        }
    }

    pub fn storage(&self) -> Option<&[StorageRrdRow]> {
        match self {
            RrdRows::Storage(rows) => Some(rows),
            _ => None,
        }
    }

    pub fn guest(&self) -> Option<&[GuestRrdRow]> {
        match self {
            RrdRows::Guest(rows) => Some(rows),
            _ => None,
        }
    }
}

/// A cached answer: the rows (shared: a clone is a pointer copy, and an
/// unchanged reload keeps the same `Arc`) or the error's UI text
/// (`ApiError::message()`; for a 403 it carries Proxmox's reason).
pub type CachedRows = Result<Arc<RrdRows>, String>;

#[derive(Debug, Clone, Copy, Default)]
struct KeyClock {
    /// When it is next due; `None`: never answered (due).
    next: Option<Instant>,
    in_flight: bool,
    /// Wanted while in flight: due again as soon as it answers.
    again: bool,
    failures: u32,
}

/// The history schedule for a set of sources. Pure; the clock is passed
/// in.
///
/// Only the selected range is ever due, and nothing while hidden. A pair
/// never answered is due at once (first show, a range first selected); one
/// answered is due again [`history_interval`] after its answer, or after a
/// failure `max(interval, backoff)`. One request per (source, range) is in
/// flight at most.
#[derive(Debug, Clone, Default)]
pub struct HistoryClock {
    sources: Vec<HistorySource>,
    keys: HashMap<HistoryKey, KeyClock>,
}

impl HistoryClock {
    /// `sources`, each due (for any range) now.
    pub fn new(sources: Vec<HistorySource>) -> HistoryClock {
        HistoryClock {
            sources,
            keys: HashMap::new(),
        }
    }

    pub fn sources(&self) -> &[HistorySource] {
        &self.sources
    }

    /// Replaces the sources. A dropped source's schedule is forgotten (an
    /// answer still on its way changes nothing); a new one is due at once.
    pub fn set_sources(&mut self, sources: Vec<HistorySource>) {
        self.keys.retain(|(source, _), _| sources.contains(source));
        self.sources = sources;
    }

    /// The pairs to send now: none while hidden, else each source's
    /// `selected` range if due and not in flight.
    pub fn due(&self, now: Instant, visible: bool, selected: Timeframe) -> Vec<HistoryKey> {
        if !visible {
            return Vec::new();
        }
        self.sources
            .iter()
            .map(|source| (source.clone(), selected))
            .filter(|key| match self.keys.get(key) {
                None => true,
                Some(k) => !k.in_flight && k.next.is_none_or(|next| now >= next),
            })
            .collect()
    }

    /// `key`'s request was sent; it isn't due again until it finishes.
    pub fn started(&mut self, key: &HistoryKey) {
        if !self.sources.contains(&key.0) {
            return;
        }
        let k = self.keys.entry(key.clone()).or_default();
        k.in_flight = true;
        k.again = false;
    }

    /// `key`'s request answered. A success is due again after the range's
    /// interval and resets the backoff; a failure waits
    /// `max(interval, backoff)`. Wanted meanwhile: due at once.
    pub fn finished(&mut self, key: &HistoryKey, ok: bool, now: Instant) {
        let Some(k) = self.keys.get_mut(key) else {
            return;
        };
        k.in_flight = false;
        let interval = history_interval(key.1);
        if ok {
            k.failures = 0;
            k.next = Some(now + interval);
        } else {
            k.failures = k.failures.saturating_add(1);
            k.next = Some(now + interval.max(backoff(k.failures)));
        }
        if std::mem::take(&mut k.again) {
            k.next = Some(now);
        }
    }

    /// Makes `key` due now; in flight, due again once it answers. The
    /// backoff count is kept.
    pub fn want(&mut self, key: &HistoryKey, now: Instant) {
        // Absent: never answered, so already due.
        if let Some(k) = self.keys.get_mut(key) {
            want(k, now);
        }
    }

    /// Makes every pair, of every range, due now (⌘⇧R); those in flight
    /// once they answer.
    pub fn want_all(&mut self, now: Instant) {
        for k in self.keys.values_mut() {
            want(k, now);
        }
    }

    pub fn in_flight(&self, key: &HistoryKey) -> bool {
        self.keys.get(key).is_some_and(|k| k.in_flight)
    }
}

fn want(k: &mut KeyClock, now: Instant) {
    if k.in_flight {
        k.again = true;
    } else {
        k.next = Some(k.next.map_or(now, |next| next.min(now)));
    }
}

/// One request's answer: the series, and for a storage pool its content.
struct Fetched {
    rows: Result<RrdRows, ApiError>,
    volumes: Option<Result<Vec<StorageVolume>, ApiError>>,
}

/// Runs one history request on tokio. A storage pool's content is asked
/// for after its series, in the same request.
fn fetch(
    client: ApiClient,
    node: String,
    source: HistorySource,
    tf: Timeframe,
) -> impl Future<Output = Fetched> {
    let host = client.host().to_owned();
    let storage = matches!(source, HistorySource::Storage(_));
    let work = on_tokio(async move {
        match source {
            HistorySource::Node => Fetched {
                rows: client.node_rrd(&node, tf).await.map(RrdRows::Node),
                volumes: None,
            },
            HistorySource::Storage(storage) => {
                let rows = client.storage_rrd(&node, &storage, tf).await;
                let volumes = client.storage_content(&node, &storage).await;
                Fetched {
                    rows: rows.map(RrdRows::Storage),
                    volumes: Some(volumes),
                }
            }
            HistorySource::Guest { kind, vmid } => Fetched {
                rows: client
                    .guest_rrd(&node, kind, vmid, tf)
                    .await
                    .map(RrdRows::Guest),
                volumes: None,
            },
        }
    });
    async move {
        work.await.unwrap_or_else(|| Fetched {
            rows: Err(task_stopped(host.clone())),
            volumes: storage.then(|| Err(task_stopped(host))),
        })
    }
}

/// Caches `rows` under `key`. Whether the cache changed: the same rows (or
/// the same error) again leave the entry, and its `Arc`, as they were.
fn store_rows<K: Eq + Hash>(
    cache: &mut HashMap<K, CachedRows>,
    key: K,
    rows: Result<RrdRows, ApiError>,
) -> bool {
    let new = rows.map_err(|e| e.message());
    let same = match (cache.get(&key), &new) {
        (Some(Ok(old)), Ok(new)) => **old == *new,
        (Some(Err(old)), Err(new)) => old == new,
        _ => false,
    };
    if !same {
        cache.insert(key, new.map(Arc::new));
    }
    !same
}

/// The server isn't up to date: what is shown may be old.
pub(crate) fn state_stale(state: Option<&ServerState>) -> bool {
    state.is_none_or(|s| s.halted() || s.stale || s.error().is_some())
}

/// The server's endpoint generation now (`None`: removed).
pub(crate) fn endpoint_gen(servers: &Entity<Servers>, server: &str, cx: &gpui::App) -> Option<u64> {
    servers.read(cx).state(server).map(|s| s.endpoint_gen())
}

/// The server's `resources_seq` now (0: removed).
fn resources_seq(servers: &Entity<Servers>, server: &str, cx: &gpui::App) -> u64 {
    servers
        .read(cx)
        .state(server)
        .map_or(0, |s| s.resources_seq())
}

/// The 1 s timer of a visible overview, calling `tick` until the entity is
/// dropped (or the timer is).
pub(crate) fn tick_timer<T: 'static>(
    cx: &mut Context<T>,
    tick: fn(&mut T, &mut Context<T>),
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            if this.update(cx, tick).is_err() {
                break;
            }
        }
    })
}

/// The active storage pools on `node` (status `available`), sorted.
fn active_storages(resources: &[Resource], node: &str) -> Vec<String> {
    let mut storages: Vec<String> = resources
        .iter()
        .filter_map(|r| match r {
            Resource::Storage {
                node: on,
                storage,
                status,
                ..
            } if on == node && status.as_deref() == Some("available") => Some(storage.clone()),
            _ => None,
        })
        .collect();
    storages.sort();
    storages.dedup();
    storages
}

/// The `(netin, netout)` counters of the guests on `node` that have both.
fn net_counters(resources: &[Resource], node: &str) -> BTreeMap<u32, (u64, u64)> {
    resources
        .iter()
        .filter_map(|r| match r {
            Resource::Guest {
                vmid,
                node: on,
                netin: Some(netin),
                netout: Some(netout),
                ..
            } if on == node => Some((*vmid, (*netin, *netout))),
            _ => None,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeDataEvent {
    /// Something the overview shows changed: the selected range, its rows, a
    /// pool's content, the pools, the net samples, staleness or goneness.
    /// Never sent for an answer equal to what was cached, nor for a range
    /// not selected.
    Changed,
}

/// One node overview's data. Created hidden; the workspace calls
/// [`set_visible`](Self::set_visible) as its overview is shown and hidden.
///
/// The fields are for reading; change them only through the methods.
pub struct NodeData {
    pub server: String,
    pub node: String,
    /// The selected range; only it is fetched. Default `Day`.
    pub range: Timeframe,
    /// Every answer, per (source, range), kept across range switches.
    /// Read the selected range's with [`rows`](Self::rows).
    pub cache: HashMap<HistoryKey, CachedRows>,
    /// The active pools on this node (status `available` in the server's
    /// resources), sorted. Each is a [`HistorySource::Storage`]. In pool
    /// mode, just that pool while it is active.
    pub storages: Vec<String>,
    /// Pool mode ([`Self::new_pool`]): the one pool shown, and no node
    /// series.
    pub pool: Option<String>,
    /// Each active pool's content (or its error text), loaded with its
    /// series.
    pub volumes: HashMap<String, Result<Vec<StorageVolume>, String>>,
    /// The two latest network samples of this node's guests (previous,
    /// latest), one per resources update, timed as each update arrived.
    /// A rate needs both.
    pub net: (Option<NetSample>, Option<NetSample>),
    pub visible: bool,
    /// A resources list fetched after the overview opened doesn't have the node.
    pub gone: bool,
    /// The server isn't up to date (connecting, disconnected, failing or
    /// removed): what is shown may be old. Never makes the node `gone`.
    pub stale: bool,
    servers: Entity<Servers>,
    /// The server's `resources_seq` when the overview opened (or the server was
    /// reset): only a later list can make the node gone.
    opened_seq: u64,
    /// The `resources_seq` of the latest net sample (or of the list there
    /// when the overview opened, whose arrival time isn't known).
    net_seq: u64,
    clock: HistoryClock,
    /// The request in flight per key. Dropping one aborts it.
    requests: HashMap<HistoryKey, Task<()>>,
    /// The 1 s timer; only while visible.
    timer: Option<Task<()>>,
    _servers_sub: Subscription,
    /// Tests: how many times `refresh_all` ran.
    #[cfg(test)]
    refreshes: usize,
}

impl EventEmitter<NodeDataEvent> for NodeData {}

impl NodeData {
    /// Node `node` of server `server`. Hidden: nothing is fetched until
    /// shown.
    pub fn new(
        servers: Entity<Servers>,
        server: String,
        node: String,
        cx: &mut Context<Self>,
    ) -> NodeData {
        Self::with_pool(servers, server, node, None, cx)
    }

    /// Storage pool `storage` on node `node` of server `server`: only its
    /// series and content, never the node's. Hidden: nothing is fetched
    /// until shown.
    pub fn new_pool(
        servers: Entity<Servers>,
        server: String,
        node: String,
        storage: String,
        cx: &mut Context<Self>,
    ) -> NodeData {
        Self::with_pool(servers, server, node, Some(storage), cx)
    }

    fn with_pool(
        servers: Entity<Servers>,
        server: String,
        node: String,
        pool: Option<String>,
        cx: &mut Context<Self>,
    ) -> NodeData {
        let sub = cx.subscribe(&servers, |this, _, event, cx| this.on_servers(event, cx));
        let seq = resources_seq(&servers, &server, cx);
        let mut data = NodeData {
            server,
            node,
            range: Timeframe::Day,
            cache: HashMap::new(),
            storages: Vec::new(),
            pool,
            volumes: HashMap::new(),
            net: (None, None),
            visible: false,
            gone: false,
            stale: false,
            servers,
            opened_seq: seq,
            net_seq: seq,
            clock: HistoryClock::new(Vec::new()),
            requests: HashMap::new(),
            timer: None,
            _servers_sub: sub,
            #[cfg(test)]
            refreshes: 0,
        };
        data.clock = HistoryClock::new(data.sources());
        data.sync(cx);
        data
    }

    /// Shows or hides the overview's data. Shown, it fetches what is due at once and
    /// then checks every second; hidden, it sends nothing (answers already
    /// on the way are still kept).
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

    /// Selects `range`. Its cached rows (if any) show at once; it is
    /// fetched only if never loaded or its interval is over.
    pub fn set_range(&mut self, range: Timeframe, cx: &mut Context<Self>) {
        if range == self.range {
            return;
        }
        self.range = range;
        self.changed(cx);
        self.tick(cx);
    }

    /// ⌘⇧R: every series (and pool content) again; the selected range at
    /// once, the others when next selected.
    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.refreshes += 1;
        }
        self.clock.want_all(cx.background_executor().now());
        self.tick(cx);
    }

    /// Tests: how many times `refresh_all` ran.
    #[cfg(test)]
    pub(crate) fn refreshes(&self) -> usize {
        self.refreshes
    }

    /// The sources this overview draws: the node (not in pool mode), then
    /// each active pool.
    pub fn sources(&self) -> Vec<HistorySource> {
        self.pool
            .is_none()
            .then_some(HistorySource::Node)
            .into_iter()
            .chain(self.storages.iter().cloned().map(HistorySource::Storage))
            .collect()
    }

    /// `source`'s cached answer for the selected range; `None`: not loaded
    /// yet.
    pub fn rows(&self, source: &HistorySource) -> Option<&CachedRows> {
        self.cache.get(&(source.clone(), self.range))
    }

    /// `source`'s selected range is being fetched.
    pub fn loading(&self, source: &HistorySource) -> bool {
        self.clock.in_flight(&(source.clone(), self.range))
    }

    /// Tests: a request is in flight.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        !self.requests.is_empty()
    }

    /// Tests: `rows` as `source`'s answer for the selected range, and
    /// `volumes` as a pool's content, told as a change.
    #[cfg(test)]
    pub(crate) fn set_rows_for_test(
        &mut self,
        source: HistorySource,
        rows: CachedRows,
        volumes: Option<Vec<StorageVolume>>,
        cx: &mut Context<Self>,
    ) {
        if let (HistorySource::Storage(storage), Some(volumes)) = (&source, volumes) {
            self.volumes.insert(storage.clone(), Ok(volumes));
        }
        self.cache.insert((source, self.range), rows);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(NodeDataEvent::Changed);
        cx.notify();
    }

    fn on_servers(&mut self, event: &ServersEvent, cx: &mut Context<Self>) {
        match event {
            ServersEvent::Reset(id) if *id == self.server => self.reset(cx),
            ServersEvent::Changed(id) if *id == self.server => {
                // A resources update arrives with this event: sample its
                // counters now.
                let sampled = self.sample_net(cx);
                if self.sync(cx) || sampled {
                    self.changed(cx);
                }
                // A pool or the node back: fetch now, not on the next tick.
                self.tick(cx);
            }
            _ => {}
        }
    }

    /// Takes a net sample if the server's resources list is new. Whether
    /// `net` changed.
    fn sample_net(&mut self, cx: &mut Context<Self>) -> bool {
        let at = cx.background_executor().now();
        let Some(state) = self.servers.read(cx).state(&self.server) else {
            return false;
        };
        let seq = state.resources_seq();
        if seq == self.net_seq {
            return false;
        }
        self.net_seq = seq;
        let counters = net_counters(&state.resources, &self.node);
        if counters.is_empty() && self.net.1.as_ref().is_none_or(|s| s.counters.is_empty()) {
            return false;
        }
        // Proxmox refreshes these counters about every 10 s, but the list is
        // polled every 5: equal counters are the same sample, not a new one.
        // Once the last sample is old, equal counters are a real idle: take
        // one so the rate drops to 0.
        if self
            .net
            .1
            .as_ref()
            .is_some_and(|s| s.counters == counters && at - s.at < NET_SAME_SAMPLE_WINDOW)
        {
            return false;
        }
        self.net = (self.net.1.take(), Some(NetSample { at, counters }));
        true
    }

    /// The server was removed or now points elsewhere: drop what was
    /// fetched and what is in flight, and start over.
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.clock = HistoryClock::new(self.sources());
        self.requests.clear();
        self.cache.clear();
        self.volumes.clear();
        self.net = (None, None);
        self.gone = false;
        let seq = resources_seq(&self.servers, &self.server, cx);
        self.opened_seq = seq;
        self.net_seq = seq;
        self.sync(cx);
        self.changed(cx);
        self.tick(cx);
    }

    /// Re-reads the server: staleness, goneness and the active pools.
    /// Whether anything changed.
    fn sync(&mut self, cx: &mut Context<Self>) -> bool {
        let before = (self.stale, self.gone);
        let state = self.servers.read(cx).state(&self.server);
        self.stale = state_stale(state);
        let mut storages = None;
        if let Some(state) = state {
            let listed = state
                .resources
                .iter()
                .any(|r| matches!(r, Resource::Node { node, .. } if *node == self.node));
            if listed {
                self.gone = false;
            } else if state.resources_seq() > self.opened_seq {
                // Only a list fetched since the overview opened says so.
                self.gone = true;
            }
            let mut active = active_storages(&state.resources, &self.node);
            if let Some(pool) = &self.pool {
                active.retain(|s| s == pool);
            }
            storages = Some(active);
        }
        let mut changed = before != (self.stale, self.gone);
        if let Some(storages) = storages
            && storages != self.storages
        {
            self.storages = storages;
            self.prune();
            changed = true;
        }
        changed
    }

    /// [`Self::sync`], telling the view if anything changed.
    fn resync(&mut self, cx: &mut Context<Self>) {
        if self.sync(cx) {
            self.changed(cx);
        }
    }

    /// The pools changed: schedule the new ones, forget the old ones.
    fn prune(&mut self) {
        let sources = self.sources();
        self.clock.set_sources(sources.clone());
        self.cache.retain(|(source, _), _| sources.contains(source));
        self.requests
            .retain(|(source, _), _| sources.contains(source));
        let storages = &self.storages;
        self.volumes.retain(|storage, _| storages.contains(storage));
    }

    /// Re-reads the server and sends what is due (if visible).
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.resync(cx);
        if !self.visible || self.gone {
            return;
        }
        let Some((client, endpoint_gen)) = self.servers.read(cx).client_for(&self.server) else {
            return;
        };
        let now = cx.background_executor().now();
        for key in self.clock.due(now, true, self.range) {
            self.clock.started(&key);
            let node = self.node.clone();
            let work = fetch(client.clone(), node.clone(), key.0.clone(), key.1);
            let answered = key.clone();
            let task = cx.spawn(async move |this, cx| {
                let fetched = work.await;
                let _ = this.update(cx, |data, cx| {
                    data.on_fetched(answered, endpoint_gen, &node, fetched, cx)
                });
            });
            self.requests.insert(key, task);
        }
    }

    fn on_fetched(
        &mut self,
        key: HistoryKey,
        sent_gen: u64,
        node: &str,
        fetched: Fetched,
        cx: &mut Context<Self>,
    ) {
        self.requests.remove(&key);
        let now = cx.background_executor().now();
        self.clock.finished(&key, fetched.rows.is_ok(), now);
        if endpoint_gen(&self.servers, &self.server, cx) != Some(sent_gen) || node != self.node {
            // For a server that was removed or now points elsewhere.
            return;
        }
        if let HistorySource::Storage(storage) = &key.0
            && !self.storages.contains(storage)
        {
            // A pool no longer active here.
            return;
        }
        let shown = key.1 == self.range;
        let mut changed = store_rows(&mut self.cache, key.clone(), fetched.rows) && shown;
        if let (HistorySource::Storage(storage), Some(volumes)) = (&key.0, fetched.volumes) {
            let new = volumes.map_err(|e| e.message());
            if self.volumes.get(storage) != Some(&new) {
                self.volumes.insert(storage.clone(), new);
                changed = true;
            }
        }
        if changed {
            self.changed(cx);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestHistoryEvent {
    /// The selected range, its rows, the guest's node, staleness or
    /// goneness changed. Never sent for an answer equal to what was cached,
    /// nor for a range not selected.
    Changed,
}

/// One guest's history, for the Charts section of a guest overview: a single
/// [`HistorySource::Guest`] on the same [`HistoryClock`] schedule as a
/// node overview. Created hidden; the guest overview makes it visible only while the
/// overview is visible **and** its Charts section is selected.
///
/// The fields are for reading; change them only through the methods.
pub struct GuestHistory {
    pub server: String,
    pub vmid: u32,
    /// Re-read from the server's resources on each tick and change.
    pub kind: GuestKind,
    /// Where the guest runs now; follows a migration.
    pub node: String,
    /// The selected range; only it is fetched. Default `Day`.
    pub range: Timeframe,
    /// Every answer, per range. Read the selected one with
    /// [`rows`](Self::rows).
    pub cache: HashMap<Timeframe, CachedRows>,
    pub visible: bool,
    /// A resources list fetched after it was made doesn't have the guest.
    pub gone: bool,
    /// The server isn't up to date: what is shown may be old.
    pub stale: bool,
    servers: Entity<Servers>,
    opened_seq: u64,
    clock: HistoryClock,
    requests: HashMap<Timeframe, Task<()>>,
    timer: Option<Task<()>>,
    _servers_sub: Subscription,
}

impl EventEmitter<GuestHistoryEvent> for GuestHistory {}

impl GuestHistory {
    /// Guest `vmid` (`kind`, on `node`, as the opener knew) of server
    /// `server`. Hidden: nothing is fetched until shown.
    pub fn new(
        servers: Entity<Servers>,
        server: String,
        vmid: u32,
        kind: GuestKind,
        node: String,
        cx: &mut Context<Self>,
    ) -> GuestHistory {
        let sub = cx.subscribe(&servers, |this, _, event, cx| this.on_servers(event, cx));
        let opened_seq = resources_seq(&servers, &server, cx);
        let mut history = GuestHistory {
            server,
            vmid,
            kind,
            node,
            range: Timeframe::Day,
            cache: HashMap::new(),
            visible: false,
            gone: false,
            stale: false,
            servers,
            opened_seq,
            clock: HistoryClock::new(vec![HistorySource::Guest { kind, vmid }]),
            requests: HashMap::new(),
            timer: None,
            _servers_sub: sub,
        };
        history.sync(cx);
        history
    }

    /// Shows or hides the series (the guest overview visible and its Charts
    /// section selected). Hidden, it sends nothing.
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

    /// Selects `range`: its cached rows show at once; fetched only if
    /// never loaded or its interval is over.
    pub fn set_range(&mut self, range: Timeframe, cx: &mut Context<Self>) {
        if range == self.range {
            return;
        }
        self.range = range;
        self.changed(cx);
        self.tick(cx);
    }

    /// ⌘⇧R: every range again; the selected one at once.
    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.clock.want_all(cx.background_executor().now());
        self.tick(cx);
    }

    /// The selected range's cached answer; `None`: not loaded yet.
    pub fn rows(&self) -> Option<&CachedRows> {
        self.cache.get(&self.range)
    }

    /// The selected range is being fetched.
    pub fn loading(&self) -> bool {
        self.clock.in_flight(&(self.source(), self.range))
    }

    /// Tests: a request is in flight.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        !self.requests.is_empty()
    }

    fn source(&self) -> HistorySource {
        HistorySource::Guest {
            kind: self.kind,
            vmid: self.vmid,
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(GuestHistoryEvent::Changed);
        cx.notify();
    }

    fn on_servers(&mut self, event: &ServersEvent, cx: &mut Context<Self>) {
        match event {
            ServersEvent::Reset(id) if *id == self.server => self.reset(cx),
            ServersEvent::Changed(id) if *id == self.server => self.tick(cx),
            _ => {}
        }
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.clock = HistoryClock::new(vec![self.source()]);
        self.requests.clear();
        self.cache.clear();
        self.gone = false;
        self.opened_seq = resources_seq(&self.servers, &self.server, cx);
        self.sync(cx);
        self.changed(cx);
        self.tick(cx);
    }

    /// Re-reads the server: staleness, and the guest's kind, node and
    /// goneness. Whether anything changed.
    fn sync(&mut self, cx: &mut Context<Self>) -> bool {
        let before = (self.stale, self.gone, self.kind, self.node.clone());
        let state = self.servers.read(cx).state(&self.server);
        self.stale = state_stale(state);
        if let Some(state) = state {
            let guest = state.resources.iter().find_map(|r| match r {
                Resource::Guest {
                    vmid, kind, node, ..
                } if *vmid == self.vmid => Some((*kind, node)),
                _ => None,
            });
            match guest {
                Some((kind, node)) => {
                    self.gone = false;
                    self.kind = kind;
                    node.clone_into(&mut self.node);
                }
                None if state.resources_seq() > self.opened_seq => self.gone = true,
                None => {}
            }
        }
        if self.kind != before.2 {
            // Another guest under the same id: its own series.
            self.clock = HistoryClock::new(vec![self.source()]);
            self.requests.clear();
            self.cache.clear();
        }
        before != (self.stale, self.gone, self.kind, self.node.clone())
    }

    fn resync(&mut self, cx: &mut Context<Self>) {
        if self.sync(cx) {
            self.changed(cx);
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.resync(cx);
        // An overview made early doesn't know its guest's node until the server's
        // resources arrive.
        if !self.visible || self.gone || self.node.is_empty() {
            return;
        }
        let Some((client, endpoint_gen)) = self.servers.read(cx).client_for(&self.server) else {
            return;
        };
        let now = cx.background_executor().now();
        for key in self.clock.due(now, true, self.range) {
            self.clock.started(&key);
            let node = self.node.clone();
            let work = fetch(client.clone(), node.clone(), key.0.clone(), key.1);
            let answered = key.clone();
            let task = cx.spawn(async move |this, cx| {
                let fetched = work.await;
                let _ = this.update(cx, |history, cx| {
                    history.on_fetched(answered, endpoint_gen, &node, fetched, cx)
                });
            });
            self.requests.insert(key.1, task);
        }
    }

    fn on_fetched(
        &mut self,
        key: HistoryKey,
        sent_gen: u64,
        node: &str,
        fetched: Fetched,
        cx: &mut Context<Self>,
    ) {
        self.requests.remove(&key.1);
        let now = cx.background_executor().now();
        self.clock.finished(&key, fetched.rows.is_ok(), now);
        if endpoint_gen(&self.servers, &self.server, cx) != Some(sent_gen) || key.0 != self.source()
        {
            return;
        }
        if node != self.node {
            // From the node the guest has left: ask where it is now.
            self.clock.want(&key, now);
            self.tick(cx);
            return;
        }
        if store_rows(&mut self.cache, key.1, fetched.rows) && key.1 == self.range {
            self.changed(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use gpui::{AppContext, TestAppContext};
    use proxmox_api::test_support::{
        HttpRequest, HttpServer, Reply, ok, reply, self_signed, serve_http,
    };
    use proxmox_api::tls::Fingerprint;
    use proxmox_api::{MemorySecrets, SecretStore, parse_resources};

    use super::*;
    use crate::runtime;
    use crate::settings::{ServerConfig, Settings};

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn local() -> HistorySource {
        HistorySource::Storage("local".into())
    }

    fn two_sources() -> HistoryClock {
        HistoryClock::new(vec![HistorySource::Node, local()])
    }

    /// Steps `clock` a second at a time over `0..span` seconds with
    /// `selected` shown, every request answering at once with `ok(key)`.
    /// When each key was sent, in seconds.
    fn run(
        clock: &mut HistoryClock,
        t0: Instant,
        span: u64,
        selected: Timeframe,
        mut ok: impl FnMut(&HistoryKey) -> bool,
    ) -> HashMap<HistoryKey, Vec<u64>> {
        let mut sent: HashMap<HistoryKey, Vec<u64>> = HashMap::new();
        for s in 0..span {
            let now = t0 + secs(s);
            for key in clock.due(now, true, selected) {
                clock.started(&key);
                sent.entry(key.clone()).or_default().push(s);
                clock.finished(&key, ok(&key), now);
            }
        }
        sent
    }

    #[test]
    fn intervals() {
        let mins: Vec<u64> = Timeframe::ALL
            .iter()
            .map(|&tf| history_interval(tf).as_secs())
            .collect();
        assert_eq!(mins, vec![60, 300, 1800, 1800, 1800]);
    }

    #[test]
    fn hidden_never_due() {
        let t0 = Instant::now();
        let mut clock = two_sources();
        for s in 0..=3600 {
            for tf in Timeframe::ALL {
                assert!(clock.due(t0 + secs(s), false, tf).is_empty(), "{s} s");
            }
        }
        clock.want_all(t0 + secs(3600));
        assert!(clock.due(t0 + secs(3601), false, Timeframe::Day).is_empty());
        // Shown: both, for the selected range only.
        let due = clock.due(t0 + secs(3601), true, Timeframe::Day);
        assert_eq!(
            due,
            vec![
                (HistorySource::Node, Timeframe::Day),
                (local(), Timeframe::Day)
            ]
        );
    }

    #[test]
    fn hour_cadence_60s() {
        let t0 = Instant::now();
        let mut clock = two_sources();
        let sent = run(&mut clock, t0, 600, Timeframe::Hour, |_| true);
        let every_minute: Vec<u64> = (0..10).map(|m| m * 60).collect();
        assert_eq!(sent[&(HistorySource::Node, Timeframe::Hour)], every_minute);
        assert_eq!(sent[&(local(), Timeframe::Hour)], every_minute);
        assert_eq!(sent.len(), 2);

        let mut clock = two_sources();
        let sent = run(&mut clock, t0, 1200, Timeframe::Day, |_| true);
        assert_eq!(
            sent[&(HistorySource::Node, Timeframe::Day)],
            vec![0, 300, 600, 900]
        );
    }

    #[test]
    fn week_cadence_30min() {
        let t0 = Instant::now();
        for tf in [Timeframe::Week, Timeframe::Month, Timeframe::Year] {
            let mut clock = two_sources();
            let sent = run(&mut clock, t0, 7200, tf, |_| true);
            assert_eq!(
                sent[&(HistorySource::Node, tf)],
                vec![0, 1800, 3600, 5400],
                "{tf:?}"
            );
        }
    }

    #[test]
    fn only_selected_range() {
        let t0 = Instant::now();
        let mut clock = two_sources();
        let sent = run(&mut clock, t0, 3500, Timeframe::Day, |_| true);
        assert!(sent.keys().all(|(_, tf)| *tf == Timeframe::Day), "{sent:?}");
        // Last loaded at 3300: Day isn't due at 3500, but Week (never
        // loaded) is, at once.
        let now = t0 + secs(3500);
        assert!(clock.due(now, true, Timeframe::Day).is_empty());
        assert_eq!(clock.due(now, true, Timeframe::Week).len(), 2);
        assert_eq!(clock.due(t0 + secs(3600), true, Timeframe::Day).len(), 2);
    }

    #[test]
    fn failure_backs_off_no_faster_than_interval() {
        let t0 = Instant::now();
        for tf in Timeframe::ALL {
            let interval = history_interval(tf).as_secs();
            let mut clock = HistoryClock::new(vec![HistorySource::Node]);
            let sent = run(&mut clock, t0, interval * 5, tf, |_| false);
            let attempts = &sent[&(HistorySource::Node, tf)];
            assert_eq!(attempts.len(), 5, "{tf:?}: {attempts:?}");
            assert!(
                attempts.windows(2).all(|w| w[1] - w[0] >= interval),
                "{tf:?}: {attempts:?}"
            );
        }
        // Even after many failures a success is back on the interval.
        let mut clock = HistoryClock::new(vec![HistorySource::Node]);
        let key = (HistorySource::Node, Timeframe::Hour);
        let now = t0 + secs(10_000);
        for _ in 0..10 {
            clock.started(&key);
            clock.finished(&key, false, now);
        }
        clock.started(&key);
        clock.finished(&key, true, now);
        assert!(clock.due(now + secs(59), true, Timeframe::Hour).is_empty());
        assert_eq!(clock.due(now + secs(60), true, Timeframe::Hour), vec![key]);
    }

    #[test]
    fn in_flight_blocks_same_key() {
        let t0 = Instant::now();
        let mut clock = two_sources();
        let node_hour = (HistorySource::Node, Timeframe::Hour);
        clock.started(&node_hour);
        assert!(clock.in_flight(&node_hour));
        for s in (0..7200).step_by(30) {
            assert!(
                !clock
                    .due(t0 + secs(s), true, Timeframe::Hour)
                    .contains(&node_hour)
            );
        }
        // Other keys are not held up.
        assert!(
            clock
                .due(t0, true, Timeframe::Hour)
                .contains(&(local(), Timeframe::Hour))
        );
        assert!(
            clock
                .due(t0, true, Timeframe::Day)
                .contains(&(HistorySource::Node, Timeframe::Day))
        );
        // Wanted while in flight: no second request; due once it answers.
        clock.want_all(t0 + secs(1));
        assert!(
            !clock
                .due(t0 + secs(2), true, Timeframe::Hour)
                .contains(&node_hour)
        );
        clock.finished(&node_hour, true, t0 + secs(3));
        assert!(!clock.in_flight(&node_hour));
        assert!(
            clock
                .due(t0 + secs(3), true, Timeframe::Hour)
                .contains(&node_hour)
        );
    }

    #[test]
    fn want_all_makes_loaded_keys_due() {
        let t0 = Instant::now();
        let mut clock = two_sources();
        run(&mut clock, t0, 10, Timeframe::Week, |_| true);
        assert!(clock.due(t0 + secs(10), true, Timeframe::Week).is_empty());
        clock.want_all(t0 + secs(10));
        assert_eq!(clock.due(t0 + secs(10), true, Timeframe::Week).len(), 2);
    }

    #[test]
    fn dropped_source_is_never_due() {
        let t0 = Instant::now();
        let mut clock = two_sources();
        let key = (local(), Timeframe::Day);
        clock.started(&key);
        clock.set_sources(vec![HistorySource::Node]);
        assert_eq!(clock.sources(), &[HistorySource::Node]);
        clock.finished(&key, true, t0);
        assert_eq!(
            clock.due(t0 + secs(4000), true, Timeframe::Day),
            vec![(HistorySource::Node, Timeframe::Day)]
        );
        assert!(!clock.in_flight(&key));
    }

    // ---- against Servers and the canned server -----------------------------

    const NODE_RRD: &str = r#"{"data":[{"time":1060,"cpu":0.2,"maxcpu":4,"memused":1024,"memtotal":4096},{"time":1000,"cpu":0.1,"maxcpu":4,"memused":null,"memtotal":4096}]}"#;
    const STORAGE_RRD: &str = r#"{"data":[{"time":1000,"used":10,"total":100}]}"#;
    const CONTENT: &str = r#"{"data":[{"volid":"local:100/vm-100-disk-0.raw","vmid":100,"content":"images","size":1024},{"volid":"local:backup/x.zst","content":"backup","size":5}]}"#;
    const GUEST_RRD: &str =
        r#"{"data":[{"time":1000,"cpu":0.5,"maxcpu":2,"mem":100,"maxmem":200}]}"#;

    /// What the canned Proxmox answers.
    struct Canned {
        resources: String,
        node_rrd: String,
        /// Every `rrddata` answers 403 with Proxmox's reason.
        forbidden: bool,
    }

    /// `pve1` and `pve2`; pools `local` (pve1, available), `off` (pve1,
    /// unavailable), `nfs` (pve2); guest 100 on pve1 and 200 on pve2 with
    /// network counters (`netin`, `netout`).
    fn resources_json(with_pve1: bool, net: (u64, u64)) -> String {
        let mut items = vec![
            r#"{"id":"node/pve2","type":"node","node":"pve2","status":"online"}"#.to_owned(),
            r#"{"id":"storage/pve1/local","type":"storage","node":"pve1","storage":"local","status":"available"}"#.to_owned(),
            r#"{"id":"storage/pve1/off","type":"storage","node":"pve1","storage":"off","status":"unavailable"}"#.to_owned(),
            r#"{"id":"storage/pve2/nfs","type":"storage","node":"pve2","storage":"nfs","status":"available"}"#.to_owned(),
            format!(
                r#"{{"id":"lxc/100","type":"lxc","node":"pve1","vmid":100,"name":"a","status":"running","template":0,"netin":{},"netout":{}}}"#,
                net.0, net.1
            ),
            r#"{"id":"qemu/200","type":"qemu","node":"pve2","vmid":200,"name":"b","status":"running","template":0,"netin":5,"netout":5}"#.to_owned(),
        ];
        if with_pve1 {
            items.push(
                r#"{"id":"node/pve1","type":"node","node":"pve1","status":"online"}"#.to_owned(),
            );
        }
        format!(r#"{{"data":[{}]}}"#, items.join(","))
    }

    fn resources(with_pve1: bool, net: (u64, u64)) -> Vec<Resource> {
        parse_resources(&resources_json(with_pve1, net)).unwrap()
    }

    fn answer(canned: &Mutex<Canned>, r: &HttpRequest) -> Reply {
        let canned = canned.lock().unwrap();
        let path = r.target.split('?').next().unwrap_or_default();
        if path.ends_with("/version") {
            ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
        } else if path.ends_with("/cluster/status") || path.ends_with("/cluster/tasks") {
            ok(r#"{"data":[]}"#)
        } else if path.ends_with("/cluster/resources") {
            ok(&canned.resources)
        } else if path.ends_with("/rrddata") {
            if canned.forbidden {
                reply(
                    "403 Permission check failed (/nodes/pve1, Sys.Audit)",
                    r#"{"data":null}"#,
                )
            } else if path.contains("/storage/") {
                ok(STORAGE_RRD)
            } else if path.contains("/lxc/") || path.contains("/qemu/") {
                ok(GUEST_RRD)
            } else {
                ok(&canned.node_rrd)
            }
        } else if path.ends_with("/content") {
            ok(CONTENT)
        } else {
            reply("404 Not Found", r#"{"data":null}"#)
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        server: HttpServer,
        canned: Arc<Mutex<Canned>>,
        servers: Entity<Servers>,
    }

    /// Server `s1` pinned to a canned server on 127.0.0.1, with a client
    /// and the resources of [`resources_json`].
    fn env(cx: &mut TestAppContext) -> Env {
        let leaf = self_signed(&["pve.test"]);
        let canned = Arc::new(Mutex::new(Canned {
            resources: resources_json(true, (0, 0)),
            node_rrd: NODE_RRD.into(),
            forbidden: false,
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
        settings.upsert_server(config);
        settings.save(&path).unwrap();
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        cx.run_until_parked();
        servers.update(cx, |s, cx| {
            s.set_client_for_test("s1", cx);
            s.set_resources_for_test("s1", resources(true, (0, 0)), cx);
        });
        Env {
            _dir: dir,
            server,
            canned,
            servers,
        }
    }

    impl Env {
        fn tab(&self, cx: &mut TestAppContext) -> Entity<NodeData> {
            let servers = self.servers.clone();
            cx.new(|cx| NodeData::new(servers, "s1".into(), "pve1".into(), cx))
        }

        /// The request targets (path and query) the canned server saw from
        /// `from` on that contain `needle`.
        fn count(&self, from: usize, needle: &str) -> usize {
            self.server.requests()[from..]
                .iter()
                .filter(|r| r.target.contains(needle))
                .count()
        }

        fn mark(&self) -> usize {
            self.server.requests().len()
        }

        /// Stores `resources` as a fresh poll answer and announces it.
        fn resources(&self, resources: Vec<Resource>, cx: &mut TestAppContext) {
            self.servers.update(cx, |s, cx| {
                s.set_resources_for_test("s1", resources, cx);
                s.emit_for_test(ServersEvent::Changed("s1".into()), cx);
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

    fn settle(tab: &Entity<NodeData>, cx: &mut TestAppContext) {
        wait(cx, "requests to answer", |cx| {
            tab.read_with(cx, |d, _| !d.busy())
        });
    }

    /// Moves the fake clock on `n` seconds, a second at a time, letting
    /// each tick's requests answer.
    fn advance(tab: &Entity<NodeData>, n: u64, cx: &mut TestAppContext) {
        for _ in 0..n {
            cx.executor().advance_clock(secs(1));
            settle(tab, cx);
        }
    }

    /// Counts the overview's `Changed` events.
    fn changes(tab: &Entity<NodeData>, cx: &mut TestAppContext) -> Arc<Mutex<usize>> {
        let count = Arc::new(Mutex::new(0));
        let sink = count.clone();
        cx.update(|cx| {
            cx.subscribe(tab, move |_, _: &NodeDataEvent, _| {
                *sink.lock().unwrap() += 1
            })
            .detach()
        });
        count
    }

    /// Review Focus #4: a hidden node overview sends nothing over an hour.
    #[test]
    fn hidden_node_tab_never_fetches() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        for _ in 0..60 {
            cx.executor().advance_clock(secs(60));
            cx.run_until_parked();
        }
        assert_eq!(env.count(0, "rrddata"), 0);
        assert_eq!(env.count(0, "/content"), 0);
        tab.read_with(&cx, |d, _| {
            assert!(d.cache.is_empty() && d.volumes.is_empty());
            assert_eq!(d.storages, vec!["local".to_owned()]);
        });
        // Shown: it fetches at once.
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        assert_eq!(env.count(0, "/nodes/pve1/rrddata?timeframe=day"), 1);
        // Hidden again: nothing more.
        tab.update(&mut cx, |d, cx| d.set_visible(false, cx));
        let mark = env.mark();
        for _ in 0..60 {
            cx.executor().advance_clock(secs(60));
            cx.run_until_parked();
        }
        assert_eq!(env.count(mark, "rrddata"), 0);
        env.stop(&mut cx);
    }

    #[test]
    fn range_switch_uses_cache() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.range, Timeframe::Day);
            let Some(Ok(rows)) = d.rows(&HistorySource::Node) else {
                panic!("no day rows: {:?}", d.rows(&HistorySource::Node));
            };
            let RrdRows::Node(rows) = &**rows else {
                panic!("not node rows")
            };
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].time, 1000, "sorted");
            assert_eq!(rows[0].memused, None, "a null is a gap");
        });
        assert_eq!(env.count(0, "timeframe=day"), 2, "node and local");

        let mark = env.mark();
        tab.update(&mut cx, |d, cx| d.set_range(Timeframe::Week, cx));
        settle(&tab, &mut cx);
        assert_eq!(env.count(mark, "timeframe=week"), 2);
        assert_eq!(env.count(mark, "timeframe=day"), 0);

        // Back to Day: its rows are there at once, with no request.
        let mark = env.mark();
        tab.update(&mut cx, |d, cx| {
            d.set_range(Timeframe::Day, cx);
            assert!(matches!(d.rows(&HistorySource::Node), Some(Ok(_))));
            assert!(matches!(d.rows(&local()), Some(Ok(_))));
            assert!(!d.loading(&HistorySource::Node));
        });
        settle(&tab, &mut cx);
        advance(&tab, 60, &mut cx);
        assert_eq!(env.count(mark, "timeframe=day"), 0);
        tab.read_with(&cx, |d, _| {
            assert!(
                d.cache
                    .contains_key(&(HistorySource::Node, Timeframe::Week)),
                "week kept"
            );
        });
        // Its interval (5 min from the first load) brings it back.
        advance(&tab, 241, &mut cx);
        assert_eq!(env.count(mark, "timeframe=day"), 2);
        assert_eq!(env.count(mark, "timeframe=week"), 0);
        env.stop(&mut cx);
    }

    #[test]
    fn storage_content_loaded_with_chart() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.storages, vec!["local".to_owned()], "active, on pve1");
            let Some(Ok(volumes)) = d.volumes.get("local") else {
                panic!("no content: {:?}", d.volumes);
            };
            assert_eq!(volumes.len(), 2);
            assert_eq!(volumes[0].vmid, Some(100));
            assert!(matches!(d.rows(&local()), Some(Ok(rows)) if matches!(&**rows, RrdRows::Storage(r) if r.len() == 1)));
        });
        assert_eq!(env.count(0, "/storage/local/rrddata"), 1);
        assert_eq!(env.count(0, "/storage/local/content"), 1);
        assert_eq!(env.count(0, "/storage/off/"), 0);
        assert_eq!(env.count(0, "/storage/nfs/"), 0);
        // They reload together.
        tab.update(&mut cx, |d, cx| d.refresh_all(cx));
        settle(&tab, &mut cx);
        assert_eq!(env.count(0, "/storage/local/rrddata"), 2);
        assert_eq!(env.count(0, "/storage/local/content"), 2);
        env.stop(&mut cx);
    }

    /// A pool page fetches its pool's series and content, never the node's
    /// series nor another pool's; an unavailable pool fetches nothing.
    #[test]
    fn pool_mode_fetches_only_its_pool() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let pool = |storage: &str, cx: &mut TestAppContext| {
            let servers = env.servers.clone();
            let storage = storage.to_owned();
            cx.new(|cx| NodeData::new_pool(servers, "s1".into(), "pve1".into(), storage, cx))
        };
        let tab = pool("local", &mut cx);
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.pool.as_deref(), Some("local"));
            assert_eq!(d.storages, vec!["local".to_owned()]);
            assert_eq!(d.sources(), vec![local()]);
        });
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        advance(&tab, 301, &mut cx);
        assert_eq!(env.count(0, "/nodes/pve1/storage/local/rrddata"), 2);
        assert_eq!(env.count(0, "/nodes/pve1/storage/local/content"), 2);
        assert_eq!(env.count(0, "/nodes/pve1/rrddata"), 0, "no node series");
        assert_eq!(env.count(0, "rrddata"), 2, "nothing else");
        tab.update(&mut cx, |d, cx| d.set_visible(false, cx));

        let off = pool("off", &mut cx);
        off.read_with(&cx, |d, _| {
            assert!(d.storages.is_empty(), "unavailable");
            assert!(d.sources().is_empty());
        });
        let mark = env.mark();
        off.update(&mut cx, |d, cx| d.set_visible(true, cx));
        advance(&off, 60, &mut cx);
        assert_eq!(env.count(mark, "rrddata"), 0);
        assert_eq!(env.count(mark, "/content"), 0);
        env.stop(&mut cx);
    }

    /// The M4 I2 rule: a 403 keeps Proxmox's text in place of the chart,
    /// and raises nothing on `Servers`.
    #[test]
    fn forbidden_shows_message_no_notice() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        env.canned.lock().unwrap().forbidden = true;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&env.servers, move |_, e: &ServersEvent, _| {
                sink.lock().unwrap().push(e.clone())
            })
            .detach()
        });
        let tab = env.tab(&mut cx);
        let changed = changes(&tab, &mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        tab.read_with(&cx, |d, _| {
            let Some(Err(text)) = d.rows(&HistorySource::Node) else {
                panic!("not an error: {:?}", d.rows(&HistorySource::Node));
            };
            assert!(
                text.contains("Permission check failed (/nodes/pve1, Sys.Audit)"),
                "{text}"
            );
            assert!(matches!(d.rows(&local()), Some(Err(_))));
            assert!(!d.stale);
        });
        assert!(*changed.lock().unwrap() > 0);
        assert_eq!(*seen.lock().unwrap(), Vec::<ServersEvent>::new());
        env.stop(&mut cx);
    }

    /// A reload that brings the same rows emits nothing and keeps the
    /// shared rows; different rows emit once.
    #[test]
    fn unchanged_reload_emits_nothing() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        let changed = changes(&tab, &mut cx);
        let first = tab.read_with(&cx, |d, _| match d.rows(&HistorySource::Node) {
            Some(Ok(rows)) => rows.clone(),
            other => panic!("{other:?}"),
        });
        let mark = env.mark();
        tab.update(&mut cx, |d, cx| d.refresh_all(cx));
        settle(&tab, &mut cx);
        assert_eq!(env.count(mark, "rrddata"), 2, "it did reload");
        assert_eq!(*changed.lock().unwrap(), 0);
        tab.read_with(&cx, |d, _| match d.rows(&HistorySource::Node) {
            Some(Ok(rows)) => assert!(Arc::ptr_eq(rows, &first)),
            other => panic!("{other:?}"),
        });

        env.canned.lock().unwrap().node_rrd =
            r#"{"data":[{"time":1000,"cpu":0.9,"maxcpu":4}]}"#.into();
        tab.update(&mut cx, |d, cx| d.refresh_all(cx));
        settle(&tab, &mut cx);
        assert_eq!(*changed.lock().unwrap(), 1);
        env.stop(&mut cx);
    }

    /// Net samples come from resources updates, timed as they arrive, for
    /// this node's guests only; an update already seen adds none.
    #[test]
    fn net_samples_from_resources_updates() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        tab.read_with(&cx, |d, _| assert!(d.net.0.is_none() && d.net.1.is_none()));

        env.resources(resources(true, (1_000, 500)), &mut cx);
        cx.executor().advance_clock(secs(5));
        env.resources(resources(true, (6_000, 1_500)), &mut cx);
        tab.read_with(&cx, |d, _| {
            let (Some(prev), Some(now)) = &d.net else {
                panic!("two samples: {:?}", d.net);
            };
            assert_eq!(prev.counters, BTreeMap::from([(100, (1_000, 500))]));
            assert_eq!(now.counters, BTreeMap::from([(100, (6_000, 1_500))]));
            assert_eq!(now.at - prev.at, secs(5));
        });
        // The same list announced again: no new sample.
        let changed = changes(&tab, &mut cx);
        env.servers.update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Changed("s1".into()), cx)
        });
        tab.read_with(&cx, |d, _| {
            assert_eq!(d.net.0.as_ref().unwrap().counters[&100], (1_000, 500));
        });
        assert_eq!(*changed.lock().unwrap(), 0);
        env.stop(&mut cx);
    }

    /// Alternate lists carry equal counters (the server refreshes them
    /// half as often as the poll): no new sample, so the rate stays steady.
    #[test]
    fn equal_counters_are_not_a_new_sample() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        env.resources(resources(true, (1_000, 500)), &mut cx);
        cx.executor().advance_clock(secs(5));
        env.resources(resources(true, (6_000, 1_500)), &mut cx);
        let at = tab.read_with(&cx, |d, _| d.net.1.as_ref().unwrap().at);
        let rate = |cx: &TestAppContext| {
            tab.read_with(cx, |d, _| {
                let (Some(p), Some(n)) = &d.net else { panic!() };
                (n.counters[&100].0 - p.counters[&100].0, n.at - p.at)
            })
        };
        let steady = rate(&cx);
        let changed = changes(&tab, &mut cx);
        for _ in 0..2 {
            cx.executor().advance_clock(secs(5));
            env.resources(resources(true, (6_000, 1_500)), &mut cx);
            assert_eq!(rate(&cx), steady, "same rate on an unchanged list");
            tab.read_with(&cx, |d, _| assert_eq!(d.net.1.as_ref().unwrap().at, at));
        }
        assert_eq!(*changed.lock().unwrap(), 0);
        env.stop(&mut cx);
    }

    /// Equal counters age out: once the last sample is 15 s old, they are a
    /// new sample and the rate is 0.
    #[test]
    fn equal_counters_age_out_to_zero_rate() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        env.resources(resources(true, (1_000, 500)), &mut cx);
        cx.executor().advance_clock(secs(5));
        env.resources(resources(true, (6_000, 1_500)), &mut cx);
        let at = tab.read_with(&cx, |d, _| d.net.1.as_ref().unwrap().at);
        cx.executor().advance_clock(secs(5));
        env.resources(resources(true, (6_000, 1_500)), &mut cx);
        tab.read_with(&cx, |d, _| assert_eq!(d.net.1.as_ref().unwrap().at, at));
        cx.executor().advance_clock(secs(15));
        env.resources(resources(true, (6_000, 1_500)), &mut cx);
        tab.read_with(&cx, |d, _| {
            let (Some(p), Some(n)) = &d.net else { panic!() };
            assert_eq!(n.at - at, secs(20));
            assert_eq!(n.counters, p.counters, "no bytes moved: rate 0");
        });
        env.stop(&mut cx);
    }

    /// Missing from a list fetched after the overview opened: gone, and it
    /// stops asking. A list from before it opened doesn't count.
    #[test]
    fn gone_node_marks_gone() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        env.servers.update(&mut cx, |s, cx| {
            s.set_resources_for_test("s1", resources(false, (0, 0)), cx)
        });
        let tab = env.tab(&mut cx);
        tab.read_with(&cx, |d, _| assert!(!d.gone && !d.stale));
        env.resources(resources(false, (0, 0)), &mut cx);
        tab.read_with(&cx, |d, _| assert!(d.gone));
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        advance(&tab, 5, &mut cx);
        assert_eq!(env.count(0, "rrddata"), 0);
        // Back: no longer gone.
        env.resources(resources(true, (0, 0)), &mut cx);
        settle(&tab, &mut cx);
        tab.read_with(&cx, |d, _| assert!(!d.gone));
        assert_eq!(env.count(0, "/nodes/pve1/rrddata"), 1);
        env.stop(&mut cx);
    }

    /// The server pointed elsewhere: what was fetched is dropped.
    #[test]
    fn reset_clears_cache() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let tab = env.tab(&mut cx);
        tab.update(&mut cx, |d, cx| d.set_visible(true, cx));
        settle(&tab, &mut cx);
        assert!(tab.read_with(&cx, |d, _| !d.cache.is_empty()));
        env.servers.update(&mut cx, |s, cx| {
            s.emit_for_test(ServersEvent::Reset("s1".into()), cx)
        });
        tab.read_with(&cx, |d, _| {
            assert!(d.cache.is_empty() && d.volumes.is_empty());
            assert!(d.net.0.is_none() && d.net.1.is_none());
        });
        env.stop(&mut cx);
    }

    fn guest_settle(gh: &Entity<GuestHistory>, cx: &mut TestAppContext) {
        wait(cx, "requests to answer", |cx| {
            gh.read_with(cx, |d, _| !d.busy())
        });
    }

    /// Ruling E: one guest's history, polled only while visible, on the
    /// same schedule.
    #[test]
    fn guest_history_polls_only_while_visible() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let servers = env.servers.clone();
        let gh = cx.new(|cx| {
            GuestHistory::new(servers, "s1".into(), 100, GuestKind::Lxc, "pve1".into(), cx)
        });
        for _ in 0..60 {
            cx.executor().advance_clock(secs(60));
            cx.run_until_parked();
        }
        assert_eq!(env.count(0, "rrddata"), 0);

        gh.update(&mut cx, |g, cx| g.set_visible(true, cx));
        guest_settle(&gh, &mut cx);
        assert_eq!(env.count(0, "/nodes/pve1/lxc/100/rrddata?timeframe=day"), 1);
        gh.read_with(&cx, |g, _| {
            assert!(matches!(g.rows(), Some(Ok(rows)) if matches!(&**rows, RrdRows::Guest(r) if r.len() == 1)));
        });

        gh.update(&mut cx, |g, cx| g.set_range(Timeframe::Hour, cx));
        guest_settle(&gh, &mut cx);
        for _ in 0..60 {
            cx.executor().advance_clock(secs(1));
            guest_settle(&gh, &mut cx);
        }
        assert_eq!(env.count(0, "timeframe=hour"), 2, "at 0 and 60 s");

        // Hidden: nothing more.
        gh.update(&mut cx, |g, cx| g.set_visible(false, cx));
        let mark = env.mark();
        for _ in 0..10 {
            cx.executor().advance_clock(secs(60));
            cx.run_until_parked();
        }
        assert_eq!(env.count(mark, "rrddata"), 0);
        env.stop(&mut cx);
    }

    /// The guest migrated: its history is asked of the new node.
    #[test]
    fn guest_history_follows_migration() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let servers = env.servers.clone();
        let gh = cx.new(|cx| {
            GuestHistory::new(
                servers,
                "s1".into(),
                200,
                GuestKind::Qemu,
                "pve1".into(),
                cx,
            )
        });
        gh.read_with(&cx, |g, _| assert_eq!(g.node, "pve2", "from resources"));
        gh.update(&mut cx, |g, cx| g.set_visible(true, cx));
        guest_settle(&gh, &mut cx);
        assert_eq!(env.count(0, "/nodes/pve2/qemu/200/rrddata"), 1);
        assert_eq!(env.count(0, "/nodes/pve1/qemu/200/"), 0);
        env.stop(&mut cx);
    }
}
