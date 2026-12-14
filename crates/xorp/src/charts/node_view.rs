//! A node's overview: is the node full, and who is using it now.
//!
//! - A header: the node's name and a status dot (`/cluster/resources`
//!   gives no uptime, so none is shown).
//! - The range switch ([`range_switch`]): Hour, Day, Week, Month, Year;
//!   `1`…`5` pick one too (the shared `ChartRange` key context).
//! - Charts stacked in a vertical scroll: CPU, Memory, one per active
//!   storage pool, Network. Each has a header line (its latest values
//!   against the limit), the chart, and its "who" list.
//!
//! In pool mode ([`NodeData::new_pool`]) it is a storage pool's page: a
//! header (the pool's name, type, node, status and usage), the range
//! switch, and that pool's chart and who list only.
//!
//! Everything shown is built when the data or the server's resources
//! change, never in `render`: the charts and who lists are their own
//! cached views, so hovering one chart redraws only that chart.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontFeatures, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Render,
    SharedString, StatefulInteractiveElement, StyleRefinement, Styled, Subscription, Window, div,
    prelude::FluentBuilder, px,
};
use proxmox_api::{Resource, Timeframe};

use super::chart::{Chart, ChartState, embed};
use super::data::{CachedRows, HistorySource, NodeData, NodeDataEvent, RrdRows};
use super::series::{self, ChartData, Series, Unit, format_value};
use super::usage::{self, WhoLabel, WhoRow};
use crate::health::problems::used_pct;
use crate::keymap::{
    CHART_RANGE_CONTEXT, NODE_DETAIL_CONTEXT, RangeDay, RangeHour, RangeMonth, RangeWeek,
    RangeYear, Refresh,
};
use crate::servers::{Servers, ServersEvent};
use crate::theme::ActiveThemeExt;
use crate::theme::resolve::ThemeColors;

/// How much a stale tab's content is dimmed (as a guest overview's).
pub(crate) const STALE_OPACITY: f32 = 0.55;
/// One who row, and the "Show all" line.
const WHO_ROW_HEIGHT: f32 = 22.;

// ---- copy ----

/// The range switch's labels, in [`Timeframe::ALL`] order.
pub fn range_label(tf: Timeframe) -> &'static str {
    match tf {
        Timeframe::Hour => "Hour",
        Timeframe::Day => "Day",
        Timeframe::Week => "Week",
        Timeframe::Month => "Month",
        Timeframe::Year => "Year",
    }
}

/// The range's key: `1`…`5`.
fn range_key(tf: Timeframe) -> &'static str {
    match tf {
        Timeframe::Hour => "1",
        Timeframe::Day => "2",
        Timeframe::Week => "3",
        Timeframe::Month => "4",
        Timeframe::Year => "5",
    }
}

pub(crate) fn bytes(v: f64) -> String {
    format_value(v, Unit::Bytes)
}

fn rate(v: f64) -> String {
    format_value(v, Unit::BytesPerSec)
}

/// `{used} used · {cache} cache · {total}`; the cache part omitted when
/// there is none, the total when unknown. Empty with no used value.
pub fn memory_header(used: Option<f64>, cache: Option<f64>, total: Option<f64>) -> String {
    let Some(used) = used else {
        return String::new();
    };
    let mut parts = vec![format!("{} used", bytes(used))];
    if let Some(cache) = cache.filter(|c| *c > 0.0) {
        parts.push(format!("{} cache", bytes(cache)));
    }
    if let Some(total) = total {
        parts.push(bytes(total));
    }
    parts.join(" · ")
}

/// `{pct}% of {cores} cores`; just the percentage when the cores are
/// unknown. Empty with no percentage.
pub fn cpu_header(pct: Option<f64>, cores: Option<f64>) -> String {
    let Some(pct) = pct else {
        return String::new();
    };
    let pct = format_value(pct, Unit::Percent);
    match cores {
        Some(cores) => format!("{pct} of {cores:.0} cores"),
        None => pct,
    }
}

/// `{used} / {total}`; just the used value when the size is unknown.
pub fn storage_header(used: Option<f64>, total: Option<f64>) -> String {
    match (used, total) {
        (Some(used), Some(total)) => format!("{} / {}", bytes(used), bytes(total)),
        (Some(used), None) => bytes(used),
        (None, _) => String::new(),
    }
}

/// `↓ {in} ↑ {out}`. Empty with neither.
pub fn network_header(rx: Option<f64>, tx: Option<f64>) -> String {
    if rx.is_none() && tx.is_none() {
        return String::new();
    }
    let show = |v: Option<f64>| v.map_or_else(|| "–".to_owned(), rate);
    format!("↓ {} ↑ {}", show(rx), show(tx))
}

/// The Memory header's note when running guests are assigned more than
/// the node has.
pub fn overcommit_note(assigned: u64, total: u64) -> String {
    format!(
        "Guests are assigned {} of {}",
        bytes(assigned as f64),
        bytes(total as f64)
    )
}

/// What a tab shows for a node that no longer exists.
pub fn node_gone_text(node: &str, label: &str) -> String {
    format!("Node {node} no longer exists on {label}.")
}

/// A pool page's muted line: `{plugintype} · {node} · {status}`, each part
/// that is known.
pub fn pool_kind_line(plugintype: Option<&str>, node: &str, status: Option<&str>) -> String {
    [plugintype, Some(node), status]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// A pool page's usage: `{used} of {total} ({pct}%)`. Empty unless both
/// are known and the total is positive.
pub fn pool_usage(disk: Option<u64>, maxdisk: Option<u64>) -> String {
    match (disk, used_pct(disk, maxdisk)) {
        (Some(used), Some(pct)) => format!(
            "{} of {} ({pct}%)",
            bytes(used as f64),
            bytes(maxdisk.unwrap_or_default() as f64)
        ),
        _ => String::new(),
    }
}

/// What a pool page shows in place of its chart while the pool isn't
/// available.
pub fn pool_unavailable_text(storage: &str, node: &str) -> String {
    format!("{storage} is unavailable on {node}")
}

/// Which list a who row is in: how its value reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhoKind {
    Cpu,
    Memory,
    Storage,
    Network,
}

impl WhoKind {
    fn name(self) -> &'static str {
        match self {
            WhoKind::Cpu => "CPU",
            WhoKind::Memory => "Memory",
            WhoKind::Storage => "Storage",
            WhoKind::Network => "Network",
        }
    }
}

/// A who row as two parts: its name, and its value per the copy table.
pub fn who_parts(row: &WhoRow, kind: WhoKind) -> (String, String) {
    let name = match &row.label {
        WhoLabel::Guest { name, .. } => name.clone(),
        WhoLabel::Backups => "Backups".to_owned(),
        WhoLabel::Other => "Other".to_owned(),
        WhoLabel::OtherNodes => "Other nodes".to_owned(),
    };
    let value = match kind {
        WhoKind::Cpu => format!("{:.1} cores", row.value),
        WhoKind::Memory => match row.of {
            Some(of) => format!("{} of {}", bytes(row.value), bytes(of)),
            None => bytes(row.value),
        },
        WhoKind::Storage if row.allocated => format!("{} allocated", bytes(row.value)),
        WhoKind::Storage => bytes(row.value),
        WhoKind::Network => rate(row.value),
    };
    (name, value)
}

/// A who row as one line: `{name} {value}`.
pub fn who_text(row: &WhoRow, kind: WhoKind) -> String {
    let (name, value) = who_parts(row, kind);
    format!("{name} {value}")
}

pub(crate) fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

// ---- the range switch (shared with a guest overview's Charts section) ----

/// The segmented range switch, `selected` highlighted; a click calls `on`.
/// The element holding the `ChartRange` key context should also take
/// [`on_range_keys`].
pub fn range_switch<V: 'static>(
    selected: Timeframe,
    c: &ThemeColors,
    cx: &mut Context<V>,
    on: fn(&mut V, Timeframe, &mut Context<V>),
) -> AnyElement {
    let muted = c.text_muted;
    div()
        .flex()
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .bg(c.element_hover)
        .text_size(px(12.5))
        .children(Timeframe::ALL.into_iter().enumerate().map(|(i, tf)| {
            let active = tf == selected;
            div()
                .id(("chart-range", i))
                .debug_selector(move || format!("chart-range:{}", range_label(tf)))
                .px(px(12.))
                .py(px(3.))
                .rounded(px(4.))
                .flex()
                .gap(px(6.))
                .cursor_pointer()
                .text_color(if active { c.text } else { muted })
                .when(active, |d| {
                    d.bg(c.editor_background).font_weight(FontWeight::MEDIUM)
                })
                .child(range_label(tf))
                .child(div().text_color(muted).child(range_key(tf)))
                .on_click(cx.listener(move |view, _, _, cx| on(view, tf, cx)))
        }))
        .into_any_element()
}

/// Binds the range keys (`1`…`5`, in the `ChartRange` context) to `on`.
pub fn on_range_keys<E: InteractiveElement, V: 'static>(
    element: E,
    cx: &mut Context<V>,
    on: fn(&mut V, Timeframe, &mut Context<V>),
) -> E {
    element
        .on_action(cx.listener(move |v, _: &RangeHour, _, cx| on(v, Timeframe::Hour, cx)))
        .on_action(cx.listener(move |v, _: &RangeDay, _, cx| on(v, Timeframe::Day, cx)))
        .on_action(cx.listener(move |v, _: &RangeWeek, _, cx| on(v, Timeframe::Week, cx)))
        .on_action(cx.listener(move |v, _: &RangeMonth, _, cx| on(v, Timeframe::Month, cx)))
        .on_action(cx.listener(move |v, _: &RangeYear, _, cx| on(v, Timeframe::Year, cx)))
}

// ---- who lists ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhoListEvent {
    /// A guest's row was clicked.
    Open(u32),
}

/// One chart's "who" list: the top five rows, or all of them. Its own
/// view, embedded cached, so a chart's hover doesn't redraw it.
pub struct WhoList {
    kind: WhoKind,
    rows: Vec<WhoRow>,
    show_all: bool,
    #[cfg(test)]
    renders: usize,
}

impl EventEmitter<WhoListEvent> for WhoList {}

impl WhoList {
    pub fn new(kind: WhoKind) -> Self {
        WhoList {
            kind,
            rows: Vec::new(),
            show_all: false,
            #[cfg(test)]
            renders: 0,
        }
    }

    /// Redrawn only when the rows changed.
    pub fn set_rows(&mut self, rows: Vec<WhoRow>, cx: &mut Context<Self>) {
        if rows != self.rows {
            self.rows = rows;
            cx.notify();
        }
    }

    /// The rows drawn.
    pub fn shown(&self) -> &[WhoRow] {
        usage::top(&self.rows, self.show_all)
    }

    /// "Show all" / "Show fewer".
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.show_all = !self.show_all;
        cx.notify();
    }

    fn expandable(&self) -> bool {
        usage::top(&self.rows, false).len() < self.rows.len()
    }

    /// Its height as drawn, for embedding it cached.
    pub fn height(&self) -> Pixels {
        let lines = self.shown().len() + usize::from(self.expandable());
        px(WHO_ROW_HEIGHT * lines as f32)
    }

    #[cfg(test)]
    pub(crate) fn renders(&self) -> usize {
        self.renders
    }
}

impl Render for WhoList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        let kind = self.kind;
        let rows = self.shown().iter().enumerate().map(|(i, row)| {
            let (name, value) = who_parts(row, kind);
            let vmid = match row.label {
                WhoLabel::Guest { vmid, .. } => Some(vmid),
                _ => None,
            };
            div()
                .id(("who-row", i))
                .h(px(WHO_ROW_HEIGHT))
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(12.))
                .rounded(px(4.))
                .child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .when(vmid.is_none(), |d| d.text_color(muted))
                        .child(name),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(muted)
                        .font_features(tabular())
                        .child(value),
                )
                .when_some(vmid, |d, vmid| {
                    d.debug_selector(move || format!("who-row:{}:{vmid}", kind.name()))
                        .cursor_pointer()
                        .hover(|s| s.bg(c.ghost_element_hover))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(WhoListEvent::Open(vmid))))
                })
        });
        let toggle = self.expandable().then(|| {
            div()
                .id("who-toggle")
                .h(px(WHO_ROW_HEIGHT))
                .px(px(6.))
                .flex()
                .items_center()
                .cursor_pointer()
                .text_color(c.text_accent)
                .child(if self.show_all {
                    "Show fewer"
                } else {
                    "Show all"
                })
                .on_click(cx.listener(|list, _, _, cx| list.toggle(cx)))
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .text_size(px(12.5))
            .children(rows)
            .children(toggle)
    }
}

// ---- the tab ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeDetailEvent {
    /// Show a guest's overview (clicked in a who list): its row is
    /// selected.
    OpenGuest { vmid: u32 },
}

/// A source's answer as last given to its charts.
#[derive(Clone)]
pub(crate) enum Shown {
    Loading,
    Rows(Arc<RrdRows>),
    Error(String),
}

impl Shown {
    pub(crate) fn of(rows: Option<&CachedRows>) -> Shown {
        match rows {
            None => Shown::Loading,
            Some(Ok(rows)) => Shown::Rows(rows.clone()),
            Some(Err(text)) => Shown::Error(text.clone()),
        }
    }

    /// The same answer: unchanged rows keep their `Arc`.
    pub(crate) fn same(&self, other: &Shown) -> bool {
        match (self, other) {
            (Shown::Loading, Shown::Loading) => true,
            (Shown::Rows(a), Shown::Rows(b)) => Arc::ptr_eq(a, b),
            (Shown::Error(a), Shown::Error(b)) => a == b,
            _ => false,
        }
    }

    pub(crate) fn rows(&self) -> Option<&RrdRows> {
        match self {
            Shown::Rows(rows) => Some(rows),
            _ => None,
        }
    }
}

/// One chart with its header line and who list.
struct Section {
    title: SharedString,
    header: SharedString,
    /// The Memory chart's overcommit note.
    note: Option<SharedString>,
    chart: Entity<Chart>,
    who: Entity<WhoList>,
    _who_events: Subscription,
}

impl Section {
    fn new(title: impl Into<SharedString>, kind: WhoKind, cx: &mut Context<NodeDetail>) -> Self {
        let chart = cx.new(Chart::new);
        let who = cx.new(|_| WhoList::new(kind));
        let events = cx.subscribe(&who, |_, _, event: &WhoListEvent, cx| match event {
            WhoListEvent::Open(vmid) => cx.emit(NodeDetailEvent::OpenGuest { vmid: *vmid }),
        });
        Section {
            title: title.into(),
            header: SharedString::default(),
            note: None,
            chart,
            who,
            _who_events: events,
        }
    }

    /// Gives the chart `shown` (built by `build` when there are rows) and
    /// returns what it drew.
    fn show(
        &mut self,
        shown: &Shown,
        range: Timeframe,
        build: impl FnOnce(&RrdRows) -> Option<ChartData>,
        cx: &mut Context<NodeDetail>,
    ) -> Option<ChartData> {
        let (data, state) = match shown {
            Shown::Loading => (None, ChartState::Loading),
            Shown::Error(text) => (None, ChartState::Error(text.clone())),
            Shown::Rows(rows) if rows.is_empty() => (None, ChartState::Empty),
            Shown::Rows(rows) => (build(rows), ChartState::Ready),
        };
        self.chart.update(cx, |c, cx| {
            c.set_data(data.clone(), range, cx);
            c.set_state(state, cx);
        });
        data
    }

    fn render(&self, cx: &App, c: &ThemeColors) -> AnyElement {
        let muted = c.text_muted;
        let title = self.title.clone();
        let who_height = self.who.read(cx).height();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap(px(10.))
                    .child(div().font_weight(FontWeight::MEDIUM).child(title.clone()))
                    .child(
                        div()
                            .text_color(muted)
                            .font_features(tabular())
                            .child(self.header.clone()),
                    )
                    .children(self.note.clone().map(|note| {
                        div()
                            .text_size(px(12.))
                            .text_color(c.warning.color)
                            .font_features(tabular())
                            .child(note)
                    })),
            )
            .child(
                div()
                    .debug_selector(move || format!("node-chart:{title}"))
                    .w_full()
                    .child(embed(&self.chart)),
            )
            .child(
                self.who
                    .clone()
                    .cached(StyleRefinement::default().w_full().h(who_height)),
            )
            .into_any_element()
    }
}

/// The latest non-null value of a series.
pub(crate) fn latest(series: Option<&Series>) -> Option<f64> {
    series?.points.iter().rev().find_map(|p| p.v)
}

/// One node's overview.
pub struct NodeDetail {
    data: Entity<NodeData>,
    servers: Entity<Servers>,
    focus_handle: FocusHandle,
    /// Pool mode: the one pool shown ([`NodeData::pool`]).
    pool: Option<String>,
    cpu: Section,
    memory: Section,
    /// One per active pool, in [`NodeData::storages`] order.
    storages: Vec<(String, Section)>,
    network: Section,
    /// The node source's answer (and range) as last drawn.
    node_shown: Option<(Timeframe, Shown)>,
    /// Each pool's answer (and range) as last drawn.
    storage_shown: HashMap<String, (Timeframe, Shown)>,
    /// The latest `memtotal` in the rows: the overcommit note's total.
    mem_total: Option<f64>,
    /// The node is online (`/cluster/resources`): its dot.
    online: bool,
    _data_events: Subscription,
    _servers_events: Subscription,
    /// Tests: how many times data was built for drawing.
    #[cfg(test)]
    builds: usize,
}

impl EventEmitter<NodeDetailEvent> for NodeDetail {}

impl NodeDetail {
    pub fn new(servers: Entity<Servers>, data: Entity<NodeData>, cx: &mut Context<Self>) -> Self {
        let data_events = cx.subscribe(&data, |this, _, event, cx| match event {
            NodeDataEvent::Changed => {
                this.refresh_charts(cx);
                this.refresh_lists(cx);
                cx.notify();
            }
        });
        let (server, pool) = {
            let data = data.read(cx);
            (data.server.clone(), data.pool.clone())
        };
        let servers_events = cx.subscribe(&servers, move |this, _, event, cx| {
            if matches!(event, ServersEvent::Changed(id) if *id == server) {
                this.refresh_lists(cx);
            }
        });
        let mut view = NodeDetail {
            data,
            servers,
            focus_handle: cx.focus_handle(),
            pool,
            cpu: Section::new("CPU", WhoKind::Cpu, cx),
            memory: Section::new("Memory", WhoKind::Memory, cx),
            storages: Vec::new(),
            network: Section::new("Network", WhoKind::Network, cx),
            node_shown: None,
            storage_shown: HashMap::new(),
            mem_total: None,
            online: false,
            _data_events: data_events,
            _servers_events: servers_events,
            #[cfg(test)]
            builds: 0,
        };
        view.refresh_charts(cx);
        view.refresh_lists(cx);
        view
    }

    /// The tab's data: what it draws, and its visibility.
    pub fn data(&self) -> &Entity<NodeData> {
        &self.data
    }

    /// Selects `range` (the switch, `1`…`5`).
    pub fn set_range(&mut self, range: Timeframe, cx: &mut Context<Self>) {
        self.data.update(cx, |d, cx| d.set_range(range, cx));
    }

    /// ⌘⇧R: every series again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.data.update(cx, |d, cx| d.refresh_all(cx));
    }

    /// The node's resource in its server's list.
    fn node_resource<'a>(&self, cx: &'a App) -> Option<&'a Resource> {
        let data = self.data.read(cx);
        let state = self.servers.read(cx).state(&data.server)?;
        state
            .resources
            .iter()
            .find(|r| matches!(r, Resource::Node { node, .. } if *node == data.node))
    }

    /// Gives each chart its source's rows for the selected range, where
    /// they changed, and rebuilds its header line.
    fn refresh_charts(&mut self, cx: &mut Context<Self>) {
        let (range, node, storages, pool) = {
            let data = self.data.read(cx);
            let storages: Vec<(String, Shown)> = data
                .storages
                .iter()
                .map(|s| {
                    let rows = data.rows(&HistorySource::Storage(s.clone()));
                    (s.clone(), Shown::of(rows))
                })
                .collect();
            (
                data.range,
                Shown::of(data.rows(&HistorySource::Node)),
                storages,
                data.pool.is_some(),
            )
        };

        // The pools: keep each one's section, add new ones, drop old ones.
        let names: Vec<&String> = storages.iter().map(|(s, _)| s).collect();
        if self
            .storages
            .iter()
            .map(|(s, _)| s)
            .ne(names.iter().copied())
        {
            let mut old: HashMap<String, Section> = self.storages.drain(..).collect();
            for name in names {
                let section = old
                    .remove(name)
                    .unwrap_or_else(|| Section::new(name.clone(), WhoKind::Storage, cx));
                self.storages.push((name.clone(), section));
            }
            let storages = &self.storages;
            self.storage_shown
                .retain(|name, _| storages.iter().any(|(s, _)| s == name));
        }

        let unchanged = |was: Option<&(Timeframe, Shown)>, now: &Shown| {
            was.is_some_and(|(tf, shown)| *tf == range && shown.same(now))
        };
        if !pool && !unchanged(self.node_shown.as_ref(), &node) {
            self.show_node(&node, range, cx);
            self.node_shown = Some((range, node));
        }
        for (name, shown) in storages {
            if unchanged(self.storage_shown.get(&name), &shown) {
                continue;
            }
            #[cfg(test)]
            {
                self.builds += 1;
            }
            if let Some((_, section)) = self.storages.iter_mut().find(|(s, _)| *s == name) {
                let data = section.show(
                    &shown,
                    range,
                    |rows| rows.storage().map(series::storage),
                    cx,
                );
                section.header = data
                    .map(|d| storage_header(latest(d.series.first()), d.limit))
                    .unwrap_or_default()
                    .into();
            }
            self.storage_shown.insert(name, (range, shown));
        }
    }

    /// The CPU, Memory and Network charts from the node's rows.
    fn show_node(&mut self, shown: &Shown, range: Timeframe, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.builds += 1;
        }
        let rows = shown.rows().and_then(RrdRows::node);
        let cores = rows
            .and_then(|rows| rows.iter().rev().find_map(|r| r.maxcpu))
            .or_else(|| match self.node_resource(cx) {
                Some(Resource::Node { maxcpu, .. }) => maxcpu.map(f64::from),
                _ => None,
            });
        let cpu = self
            .cpu
            .show(shown, range, |r| r.node().map(series::node_cpu), cx);
        self.cpu.header = cpu
            .map(|d| cpu_header(latest(d.series.first()), cores))
            .unwrap_or_default()
            .into();
        let memory = self
            .memory
            .show(shown, range, |r| r.node().map(series::node_memory), cx);
        self.mem_total = memory.as_ref().and_then(|d| d.limit);
        self.memory.header = memory
            .map(|d| memory_header(latest(d.series.first()), latest(d.band.as_ref()), d.limit))
            .unwrap_or_default()
            .into();
        let network = self
            .network
            .show(shown, range, |r| r.node().map(series::node_network), cx);
        self.network.header = network
            .map(|d| network_header(latest(d.series.first()), latest(d.series.get(1))))
            .unwrap_or_default()
            .into();
    }

    /// The who lists, the overcommit note and the status dot, from the
    /// server's resources (and the pools' content, the net samples).
    fn refresh_lists(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.builds += 1;
        }
        let node_resource = self.node_resource(cx).cloned();
        let (cpu, memory, network, storages, note) = {
            let data = self.data.read(cx);
            let resources: &[Resource] = self
                .servers
                .read(cx)
                .state(&data.server)
                .map_or(&[], |s| s.resources.as_slice());
            let node = data.node.as_str();
            let pool = self.pool.is_some();
            let network = match &data.net {
                (Some(prev), Some(now)) if !pool => usage::net_who(prev, now, node, resources),
                _ => Vec::new(),
            };
            let storages: Vec<Vec<WhoRow>> = self
                .storages
                .iter()
                .map(|(name, _)| match data.volumes.get(name) {
                    Some(Ok(volumes)) => usage::storage_who(node, volumes, resources),
                    _ => Vec::new(),
                })
                .collect();
            let total = self.mem_total.map(|t| t as u64).or(match &node_resource {
                Some(Resource::Node { maxmem, .. }) => *maxmem,
                _ => None,
            });
            let note = total
                .filter(|_| !pool)
                .and_then(|total| usage::overcommit(node, resources, total))
                .map(|(assigned, total)| SharedString::from(overcommit_note(assigned, total)));
            let (cpu, memory) = if pool {
                (Vec::new(), Vec::new())
            } else {
                (
                    usage::cpu_who(node, resources),
                    usage::memory_who(node, resources),
                )
            };
            (cpu, memory, network, storages, note)
        };
        self.cpu.who.update(cx, |l, cx| l.set_rows(cpu, cx));
        self.memory.who.update(cx, |l, cx| l.set_rows(memory, cx));
        self.network.who.update(cx, |l, cx| l.set_rows(network, cx));
        for ((_, section), rows) in self.storages.iter().zip(storages) {
            section.who.update(cx, |l, cx| l.set_rows(rows, cx));
        }
        let online =
            matches!(&node_resource, Some(Resource::Node { status, .. }) if status == "online");
        if note != self.memory.note || online != self.online {
            self.memory.note = note;
            self.online = online;
            cx.notify();
        }
    }

    /// The sections drawn: in pool mode, just the pool's.
    fn sections(&self) -> impl Iterator<Item = &Section> {
        let node = self.pool.is_none();
        node.then_some([&self.cpu, &self.memory])
            .into_iter()
            .flatten()
            .chain(self.storages.iter().map(|(_, s)| s))
            .chain(node.then_some(&self.network))
    }

    /// The pool's resource in its server's list.
    fn pool_resource<'a>(&self, pool: &str, cx: &'a App) -> Option<&'a Resource> {
        let data = self.data.read(cx);
        let state = self.servers.read(cx).state(&data.server)?;
        state.resources.iter().find(|r| {
            matches!(r, Resource::Storage { node, storage, .. }
                if *node == data.node && storage == pool)
        })
    }

    /// A pool page's header: its name, then its type, node and status
    /// (muted), then its usage.
    fn pool_header(&self, pool: &str, cx: &App) -> AnyElement {
        let (kind, usage) = match self.pool_resource(pool, cx) {
            Some(Resource::Storage {
                node,
                plugintype,
                disk,
                maxdisk,
                status,
                ..
            }) => (
                pool_kind_line(plugintype.as_deref(), node, status.as_deref()),
                pool_usage(*disk, *maxdisk),
            ),
            _ => (self.data.read(cx).node.clone(), String::new()),
        };
        div()
            .debug_selector(|| "pool-header".into())
            .flex()
            .flex_wrap()
            .items_baseline()
            .gap(px(10.))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(pool.to_owned()),
            )
            .child(div().text_color(cx.theme().colors.text_muted).child(kind))
            .child(div().font_features(tabular()).child(usage))
            .into_any_element()
    }

    fn header(&self, name: &str, gone: bool, cx: &App) -> AnyElement {
        let c = &cx.theme().colors;
        let dot = if gone {
            // A gone node's dot is fainter than an offline one's; no role.
            c.status_offline.opacity(0.5)
        } else if self.online {
            c.status_online
        } else {
            c.status_offline
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().size(px(8.)).rounded_full().bg(dot))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.to_owned()),
            )
            .child(div().text_color(c.text_muted).child("Node"))
            .into_any_element()
    }

    #[cfg(test)]
    pub(crate) fn charts(&self) -> Vec<Entity<Chart>> {
        self.sections().map(|s| s.chart.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn lists(&self) -> Vec<Entity<WhoList>> {
        self.sections().map(|s| s.who.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn builds(&self) -> usize {
        self.builds
    }

    /// Tests: each section's title, header line and note.
    #[cfg(test)]
    pub(crate) fn headers(&self) -> Vec<(String, String, Option<String>)> {
        self.sections()
            .map(|s| {
                (
                    s.title.to_string(),
                    s.header.to_string(),
                    s.note.as_ref().map(|n| n.to_string()),
                )
            })
            .collect()
    }
}

impl Focusable for NodeDetail {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NodeDetail {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let (name, server, gone, stale, range) = {
            let data = self.data.read(cx);
            (
                data.node.clone(),
                data.server.clone(),
                data.gone,
                data.stale,
                data.range,
            )
        };
        let content = if gone {
            let label = self
                .servers
                .read(cx)
                .state(&server)
                .map(|s| s.config.label.clone())
                .unwrap_or(server);
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .child(node_gone_text(&name, &label))
                .into_any_element()
        } else {
            let switch = range_switch(range, c, cx, Self::set_range);
            let mut sections: Vec<AnyElement> = self.sections().map(|s| s.render(cx, c)).collect();
            if let Some(pool) = &self.pool
                && self.storages.is_empty()
            {
                sections.push(
                    div()
                        .text_color(c.text_muted)
                        .child(pool_unavailable_text(pool, &name))
                        .into_any_element(),
                );
            }
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                // Fades the whole stale tab; no role is an element opacity.
                .when(stale, |d| d.opacity(STALE_OPACITY))
                .child(switch)
                .child(
                    div()
                        .id("node-detail-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(22.))
                                .pb(px(16.))
                                .children(sections),
                        ),
                )
                .into_any_element()
        };
        let root = div()
            .id("node-detail")
            .key_context(format!("{NODE_DETAIL_CONTEXT} {CHART_RANGE_CONTEXT}").as_str())
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|v, _: &Refresh, _, cx| v.refresh(cx)));
        on_range_keys(root, cx, Self::set_range)
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(16.))
            .bg(c.editor_background)
            .text_color(c.text)
            .text_size(px(13.))
            .child(match &self.pool {
                Some(pool) => self.pool_header(pool, cx),
                None => self.header(&name, gone, cx),
            })
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{Modifiers, TestAppContext, VisualTestContext, point, px};
    use proxmox_api::{GuestKind, MemorySecrets, NodeRrdRow, Resource, SecretStore};

    use super::super::data::{HistorySource, RrdRows};
    use super::super::usage::WhoLabel;
    use super::*;
    use crate::settings::{ServerConfig, Settings};

    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    #[test]
    fn memory_header_with_cache() {
        assert_eq!(
            memory_header(Some(38. * GIB), Some(14. * GIB), Some(64. * GIB)),
            "38.0 GiB used · 14.0 GiB cache · 64.0 GiB"
        );
    }

    #[test]
    fn memory_header_without_cache() {
        assert_eq!(
            memory_header(Some(52. * GIB), None, Some(64. * GIB)),
            "52.0 GiB used · 64.0 GiB"
        );
        assert_eq!(memory_header(None, None, None), "", "nothing yet");
    }

    #[test]
    fn overcommit_note_text() {
        assert_eq!(
            overcommit_note(80 * 1024 * 1024 * 1024, 64 * 1024 * 1024 * 1024),
            "Guests are assigned 80.0 GiB of 64.0 GiB"
        );
    }

    #[test]
    fn other_headers() {
        assert_eq!(cpu_header(Some(18.04), Some(16.)), "18% of 16 cores");
        assert_eq!(cpu_header(Some(18.04), None), "18%");
        assert_eq!(cpu_header(None, Some(16.)), "");
        let tib = 1024. * GIB;
        assert_eq!(
            storage_header(Some(1.6 * tib), Some(2.0 * tib)),
            "1.6 TiB / 2.0 TiB"
        );
        assert_eq!(
            network_header(Some(4_200_000.), Some(800_000.)),
            "↓ 4.2 MB/s ↑ 800 kB/s"
        );
        assert_eq!(network_header(None, None), "");
        assert_eq!(
            node_gone_text("pve1", "Lab"),
            "Node pve1 no longer exists on Lab."
        );
        let labels: Vec<_> = Timeframe::ALL.into_iter().map(range_label).collect();
        assert_eq!(labels, ["Hour", "Day", "Week", "Month", "Year"]);
    }

    #[test]
    fn pool_header_copy() {
        assert_eq!(
            pool_kind_line(Some("zfspool"), "pve1", Some("available")),
            "zfspool · pve1 · available"
        );
        assert_eq!(pool_kind_line(None, "pve1", None), "pve1");
        let gib = 1024 * 1024 * 1024;
        assert_eq!(
            pool_usage(Some(40 * gib), Some(100 * gib)),
            "40.0 GiB of 100 GiB (40%)"
        );
        assert_eq!(pool_usage(Some(1), Some(0)), "", "no size");
        assert_eq!(pool_usage(None, Some(100)), "");
        assert_eq!(
            pool_unavailable_text("nfs", "pve2"),
            "nfs is unavailable on pve2"
        );
    }

    fn row(label: WhoLabel, value: f64, of: Option<f64>, allocated: bool) -> WhoRow {
        WhoRow {
            label,
            value,
            of,
            allocated,
        }
    }

    fn db() -> WhoLabel {
        WhoLabel::Guest {
            vmid: 101,
            name: "db".into(),
        }
    }

    #[test]
    fn who_row_text() {
        assert_eq!(
            who_text(
                &row(db(), 18. * GIB, Some(32. * GIB), false),
                WhoKind::Memory
            ),
            "db 18.0 GiB of 32.0 GiB"
        );
        assert_eq!(
            who_text(&row(db(), 18. * GIB, None, false), WhoKind::Memory),
            "db 18.0 GiB"
        );
        assert_eq!(
            who_text(&row(db(), 2.4, Some(4.), false), WhoKind::Cpu),
            "db 2.4 cores"
        );
        assert_eq!(
            who_text(&row(db(), 32. * GIB, None, true), WhoKind::Storage),
            "db 32.0 GiB allocated"
        );
        assert_eq!(
            who_text(&row(db(), 12. * GIB, None, false), WhoKind::Storage),
            "db 12.0 GiB"
        );
        assert_eq!(
            who_text(
                &row(WhoLabel::Backups, 4. * GIB, None, false),
                WhoKind::Storage
            ),
            "Backups 4.0 GiB"
        );
        assert_eq!(
            who_text(&row(WhoLabel::Other, GIB, None, false), WhoKind::Storage),
            "Other 1.0 GiB"
        );
        assert_eq!(
            who_text(
                &row(WhoLabel::OtherNodes, GIB, None, true),
                WhoKind::Storage
            ),
            "Other nodes 1.0 GiB allocated"
        );
        assert_eq!(
            who_text(&row(db(), 1_200_000., None, false), WhoKind::Network),
            "db 1.2 MB/s"
        );
    }

    // ---- the view ----

    fn guest(vmid: u32, name: &str, cpu: f64, mem: u64, maxmem: u64) -> Resource {
        Resource::Guest {
            kind: GuestKind::Qemu,
            vmid,
            node: "pve1".into(),
            name: Some(name.into()),
            status: "running".into(),
            template: false,
            cpu: Some(cpu),
            maxcpu: Some(4),
            mem: Some(mem),
            maxmem: Some(maxmem),
            memhost: None,
            disk: None,
            maxdisk: None,
            netin: None,
            netout: None,
        }
    }

    /// Node pve1 (64 GiB) with three running guests assigned 80 GiB.
    fn resources() -> Vec<Resource> {
        let g = 1024 * 1024 * 1024;
        vec![
            Resource::Node {
                node: "pve1".into(),
                status: "online".into(),
                cpu: Some(0.18),
                maxcpu: Some(16),
                mem: Some(40 * g),
                maxmem: Some(64 * g),
                uptime: None,
            },
            guest(101, "db", 0.6, 18 * g, 32 * g),
            guest(102, "web", 0.1, 4 * g, 16 * g),
            guest(103, "ci", 0.3, 20 * g, 32 * g),
        ]
    }

    fn rrd_row(time: i64, cpu: f64) -> NodeRrdRow {
        NodeRrdRow {
            time,
            cpu: Some(cpu),
            maxcpu: Some(16.),
            memused: Some(52. * GIB),
            memtotal: Some(64. * GIB),
            memavailable: Some(26. * GIB),
            arcsize: Some(14. * GIB),
            netin: Some(4_200_000.),
            netout: Some(800_000.),
        }
    }

    struct Env {
        _dir: tempfile::TempDir,
        view: Entity<NodeDetail>,
        data: Entity<NodeData>,
        vcx: VisualTestContext,
    }

    /// A node overview for pve1 of server s1 (no secret: it never connects),
    /// its server's resources set and 300 node rows loaded.
    fn env(cx: &mut TestAppContext) -> Env {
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
        cx.update(crate::keymap::bind_keys);
        let store: Arc<dyn SecretStore> = Arc::new(MemorySecrets::new());
        let servers = cx.new(|cx| Servers::new(Some(path), store, cx));
        servers.update(cx, |s, cx| {
            s.set_resources_for_test("s1", resources(), cx);
            s.emit_for_test(crate::servers::ServersEvent::Changed("s1".into()), cx);
        });
        let data = cx.new(|cx| NodeData::new(servers.clone(), "s1".into(), "pve1".into(), cx));
        let window = cx.add_window(|_, cx| NodeDetail::new(servers.clone(), data.clone(), cx));
        let view = window.root(cx).unwrap();
        let rows: Vec<NodeRrdRow> = (0..300)
            .map(|i| rrd_row(1_000_000 + i * 60, 0.1 + (i % 7) as f64 / 100.))
            .collect();
        data.update(cx, |d, cx| {
            d.set_rows_for_test(
                HistorySource::Node,
                Ok(Arc::new(RrdRows::Node(rows))),
                None,
                cx,
            )
        });
        let vcx = VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        Env {
            _dir: dir,
            view,
            data,
            vcx,
        }
    }

    /// Headers come from the latest sample; Memory adds the overcommit
    /// note.
    #[test]
    fn headers_from_latest_sample() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let headers = env.view.read_with(&env.vcx, |v, _| v.headers());
        let titles: Vec<&str> = headers.iter().map(|h| h.0.as_str()).collect();
        assert_eq!(titles, ["CPU", "Memory", "Network"]);
        // The last row's cpu: 0.1 + (299 % 7) / 100 = 0.15.
        assert_eq!(headers[0].1, "15% of 16 cores");
        assert_eq!(headers[1].1, "38.0 GiB used · 14.0 GiB cache · 64.0 GiB");
        assert_eq!(
            headers[1].2.as_deref(),
            Some("Guests are assigned 80.0 GiB of 64.0 GiB")
        );
        assert_eq!(headers[2].1, "↓ 4.2 MB/s ↑ 800 kB/s");
        assert_eq!(headers[0].2, None);
    }

    /// An active pool gets its own section, between Memory and Network,
    /// with its header and who list; an error shows in place of a chart.
    #[test]
    fn storage_section_per_pool() {
        use proxmox_api::{StorageRrdRow, StorageVolume};

        let mut cx = TestAppContext::single();
        let mut env = env(&mut cx);
        let servers = env.view.read_with(&env.vcx, |v, _| v.servers.clone());
        let mut res = resources();
        res.push(Resource::Storage {
            node: "pve1".into(),
            storage: "local".into(),
            plugintype: Some("dir".into()),
            disk: None,
            maxdisk: None,
            status: Some("available".into()),
        });
        env.vcx.update(|_, cx| {
            servers.update(cx, |s, cx| {
                s.set_resources_for_test("s1", res, cx);
                s.emit_for_test(crate::servers::ServersEvent::Changed("s1".into()), cx);
            })
        });
        let tib = 1024. * GIB;
        let rows = vec![StorageRrdRow {
            time: 1_000_000,
            used: Some(1.6 * tib),
            total: Some(2.0 * tib),
        }];
        let volume = StorageVolume {
            volid: "local:101/vm-101-disk-0.raw".into(),
            vmid: Some(101),
            content: "images".into(),
            size: Some(32 * 1024 * 1024 * 1024),
            used: None,
        };
        env.data.update(&mut env.vcx, |d, cx| {
            d.set_rows_for_test(
                HistorySource::Storage("local".into()),
                Ok(Arc::new(RrdRows::Storage(rows))),
                Some(vec![volume]),
                cx,
            )
        });
        env.vcx.run_until_parked();
        let headers = env.view.read_with(&env.vcx, |v, _| v.headers());
        let titles: Vec<&str> = headers.iter().map(|h| h.0.as_str()).collect();
        assert_eq!(titles, ["CPU", "Memory", "local", "Network"]);
        assert_eq!(headers[2].1, "1.6 TiB / 2.0 TiB");
        let lists = env.view.read_with(&env.vcx, |v, _| v.lists());
        let shown = lists[2].read_with(&env.vcx, |l, _| {
            l.shown()
                .iter()
                .map(|r| who_text(r, WhoKind::Storage))
                .collect::<Vec<_>>()
        });
        assert_eq!(shown, ["db 32.0 GiB allocated"]);

        env.data.update(&mut env.vcx, |d, cx| {
            d.set_rows_for_test(
                HistorySource::Node,
                Err("Permission check failed".into()),
                None,
                cx,
            )
        });
        env.vcx.run_until_parked();
        assert!(
            env.vcx
                .debug_bounds("chart-message:Permission check failed")
                .is_some()
        );
        let headers = env.view.read_with(&env.vcx, |v, _| v.headers());
        assert_eq!(headers[0].1, "");
    }

    /// Review Focus #5: hovering one chart redraws only that chart: no
    /// other chart, no who list, and no data work in the tab.
    #[test]
    fn hover_redraws_only_that_chart() {
        let mut cx = TestAppContext::single();
        let mut env = env(&mut cx);
        let vcx = &mut env.vcx;
        let charts = env.view.read_with(vcx, |v, _| v.charts());
        let lists = env.view.read_with(vcx, |v, _| v.lists());
        assert_eq!(charts.len(), 3);
        assert_eq!(lists.len(), 3);
        let chart_renders = |vcx: &mut VisualTestContext| -> Vec<usize> {
            charts
                .iter()
                .map(|c| c.read_with(vcx, |c, _| c.renders()))
                .collect()
        };
        let list_renders = |vcx: &mut VisualTestContext| -> Vec<usize> {
            lists
                .iter()
                .map(|l| l.read_with(vcx, |l, _| l.renders()))
                .collect()
        };
        let before = chart_renders(vcx);
        let lists_before = list_renders(vcx);
        let builds = env.view.read_with(vcx, |v, _| v.builds());
        assert!(before.iter().all(|n| *n > 0), "all drawn: {before:?}");

        let cpu = vcx.debug_bounds("node-chart:CPU").expect("the CPU chart");
        vcx.simulate_mouse_move(cpu.center(), None, Modifiers::none());
        assert!(charts[0].read_with(vcx, |c, _| c.hover()).is_some());
        vcx.simulate_mouse_move(
            point(cpu.center().x + px(40.), cpu.center().y),
            None,
            Modifiers::none(),
        );
        let after = chart_renders(vcx);
        assert!(after[0] > before[0], "CPU redrawn");
        assert_eq!(&after[1..], &before[1..], "the other charts stay cached");
        assert_eq!(list_renders(vcx), lists_before, "who lists stay cached");
        assert_eq!(
            env.view.read_with(vcx, |v, _| v.builds()),
            builds,
            "render does no data work"
        );
    }

    /// ⌘⇧R in a focused node overview reloads every series.
    #[test]
    fn cmd_shift_r_refreshes() {
        let mut cx = TestAppContext::single();
        let mut env = env(&mut cx);
        let vcx = &mut env.vcx;
        let view = env.view.clone();
        vcx.update(|window, cx| {
            let handle = view.read(cx).focus_handle.clone();
            window.focus(&handle, cx)
        });
        assert_eq!(env.data.read_with(vcx, |d, _| d.refreshes()), 0);
        vcx.simulate_keystrokes("cmd-shift-r");
        assert_eq!(env.data.read_with(vcx, |d, _| d.refreshes()), 1);
    }

    /// Clicking a guest in a who list asks for its tab.
    #[test]
    fn who_row_click_emits_open_guest() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let mut cx = TestAppContext::single();
        let mut env = env(&mut cx);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        env.vcx.update(|_, cx| {
            cx.subscribe(&env.view, move |_, e: &NodeDetailEvent, _| {
                sink.borrow_mut().push(e.clone())
            })
            .detach()
        });
        let at = env
            .vcx
            .debug_bounds("who-row:Memory:103")
            .expect("ci in the memory list");
        env.vcx.simulate_click(at.center(), Modifiers::none());
        assert_eq!(
            *seen.borrow(),
            vec![NodeDetailEvent::OpenGuest { vmid: 103 }]
        );
    }

    /// A list shows five rows until "Show all".
    #[test]
    fn show_all_expands() {
        let mut cx = TestAppContext::single();
        let env = env(&mut cx);
        let lists = env.view.read_with(&env.vcx, |v, _| v.lists());
        lists[0].update(&mut cx, |l, cx| {
            l.set_rows(
                (0..8)
                    .map(|i| {
                        row(
                            WhoLabel::Guest {
                                vmid: 200 + i,
                                name: format!("g{i}"),
                            },
                            f64::from(8 - i),
                            None,
                            false,
                        )
                    })
                    .collect(),
                cx,
            )
        });
        let shown = |cx: &mut TestAppContext| lists[0].read_with(cx, |l, _| l.shown().len());
        assert_eq!(shown(&mut cx), 5);
        lists[0].update(&mut cx, |l, cx| l.toggle(cx));
        assert_eq!(shown(&mut cx), 8);
    }
}
