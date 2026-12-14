//! The server overview: is anything wrong with the cluster?
//!
//! - A header: the server's label and its [`HeaderState`]; unreachable,
//!   the error goes underneath and the rest is dimmed.
//! - Problems: one clickable row each (it selects the row it's about),
//!   then a muted line per node whose disk health couldn't be read.
//!   Omitted when there is neither.
//! - Nodes: a row each, by name, with CPU and memory bars and uptime for
//!   online ones; a click selects the node.
//! - The quorum line, for a cluster of more than one node.
//!
//! What it shows is built when the health data or the server changes,
//! never in `render`.

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::Resource;

use crate::charts::node_view::{STALE_OPACITY, tabular};
use crate::health::data::{DiskAccess, HealthData, HealthDataEvent};
use crate::health::problems::{HeaderState, Problem, header_text, quorum_line, uptime_text};
use crate::keymap::{Refresh, SERVER_HEALTH_CONTEXT};
use crate::meter::meter;
use crate::servers::{Servers, ServersEvent};
use crate::theme::ActiveThemeExt;
use crate::theme::resolve::ThemeColors;
use crate::tree::RowKey;

/// Widths of the nodes table's CPU, Memory and Uptime columns.
const BAR_COLUMN: f32 = 96.;
/// The bar's share of a CPU or Memory cell; the percentage takes the rest.
const METER_WIDTH: f32 = 56.;
const UPTIME_COLUMN: f32 = 56.;

// ---- copy ----

/// One row of the nodes table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRow {
    pub node: String,
    /// Its resource status is `online`.
    pub online: bool,
    /// Percentages, for an online node that reports them.
    pub cpu: Option<u64>,
    pub mem: Option<u64>,
    /// `uptime_text`, for an online node that reports it.
    pub uptime: Option<String>,
}

/// One row per node resource, sorted by name.
pub fn node_rows(resources: &[Resource]) -> Vec<NodeRow> {
    let mut rows: Vec<NodeRow> = resources
        .iter()
        .filter_map(|r| match r {
            Resource::Node {
                node,
                status,
                cpu,
                mem,
                maxmem,
                uptime,
                ..
            } => {
                let online = status == "online";
                let pct = |used: f64, total: f64| (used / total * 100.).round() as u64;
                Some(NodeRow {
                    node: node.clone(),
                    online,
                    cpu: cpu.filter(|_| online).map(|c| pct(c, 1.)),
                    mem: match (mem, maxmem) {
                        (Some(used), Some(total)) if online && *total > 0 => {
                            Some(pct(*used as f64, *total as f64))
                        }
                        _ => None,
                    },
                    uptime: uptime.filter(|_| online).map(uptime_text),
                })
            }
            _ => None,
        })
        .collect();
    rows.sort_by(|a, b| a.node.cmp(&b.node));
    rows
}

/// A CPU or Memory cell: a drawn bar of `pct` (clamped to 100) and the
/// figure beside it; empty without a figure.
fn usage(pct: Option<u64>, fill: Hsla, c: &ThemeColors) -> AnyElement {
    let cell = div()
        .flex_none()
        .w(px(BAR_COLUMN))
        .flex()
        .items_center()
        .gap(px(8.))
        .font_features(tabular());
    match pct {
        Some(pct) => cell
            .child(meter(
                pct.min(100) as f32 / 100.,
                METER_WIDTH,
                fill,
                c.meter_track,
            ))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .justify_end()
                    .text_color(c.text_muted)
                    .child(format!("{pct}%")),
            )
            .into_any_element(),
        None => cell.into_any_element(),
    }
}

/// The muted line under the problems for a node whose disk health
/// couldn't be read; none when it could.
pub fn access_note(node: &str, access: &DiskAccess) -> Option<String> {
    match access {
        DiskAccess::Ok => None,
        DiskAccess::Denied => Some(format!(
            "Disk health unavailable: the API token can't read disks on {node}"
        )),
        DiskAccess::Error(msg) => Some(format!("Disk health unavailable on {node}: {msg}")),
    }
}

// ---- the view ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerHealthEvent {
    /// A problem or a node row was clicked: select this row.
    Open(RowKey),
}

/// What the page draws, built from the data and the server.
#[derive(PartialEq)]
struct Page {
    label: String,
    header: HeaderState,
    problems: Vec<Problem>,
    notes: Vec<String>,
    nodes: Vec<NodeRow>,
    quorum: Option<String>,
}

impl Page {
    fn build(data: &Entity<HealthData>, servers: &Entity<Servers>, cx: &App) -> Page {
        let data = data.read(cx);
        let problems = data.problems(cx);
        let notes = data
            .access
            .iter()
            .filter_map(|(node, access)| access_note(node, access))
            .collect();
        let state = servers.read(cx).state(&data.server);
        Page {
            label: state.map_or_else(|| data.server.clone(), |s| s.config.label.clone()),
            header: data.header(cx),
            problems,
            notes,
            nodes: state.map_or_else(Vec::new, |s| node_rows(&s.resources)),
            quorum: state.and_then(|s| quorum_line(&s.nodes, s.quorum.as_ref())),
        }
    }
}

/// One server's health page.
pub struct ServerHealth {
    data: Entity<HealthData>,
    servers: Entity<Servers>,
    focus_handle: FocusHandle,
    page: Page,
    _data_sub: Subscription,
    /// The nodes table's figures and the quorum line change with the
    /// server's polls, not only with what the data tells.
    _servers_sub: Subscription,
}

impl EventEmitter<ServerHealthEvent> for ServerHealth {}

impl ServerHealth {
    pub fn new(servers: Entity<Servers>, data: Entity<HealthData>, cx: &mut Context<Self>) -> Self {
        let data_sub = cx.subscribe(&data, |this, _, event, cx| match event {
            HealthDataEvent::Changed => this.rebuild(cx),
        });
        let server = data.read(cx).server.clone();
        let servers_sub = cx.subscribe(&servers, move |this, _, event, cx| {
            if matches!(event, ServersEvent::Changed(id) if *id == server) {
                this.rebuild(cx);
            }
        });
        ServerHealth {
            page: Page::build(&data, &servers, cx),
            data,
            servers,
            focus_handle: cx.focus_handle(),
            _data_sub: data_sub,
            _servers_sub: servers_sub,
        }
    }

    /// ⌘⇧R: every node's disks, ZFS and failed tasks again, at once.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.data.update(cx, |d, cx| d.refresh_all(cx));
    }

    /// Rebuilds what is drawn; redraws only if it changed.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let page = Page::build(&self.data, &self.servers, cx);
        if page != self.page {
            self.page = page;
            cx.notify();
        }
    }

    fn header(&self, cx: &App) -> AnyElement {
        let c = &cx.theme().colors;
        let muted = c.text_muted;
        let state = &self.page.header;
        let color = match state {
            HeaderState::Checking => muted,
            HeaderState::Healthy => c.success.color,
            HeaderState::Problems(_) | HeaderState::Unreachable { .. } => c.warning.color,
        };
        let message = match state {
            HeaderState::Unreachable { message } if !message.is_empty() => Some(message.clone()),
            _ => None,
        };
        div()
            .debug_selector(|| "health-header".into())
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(14.))
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.page.label.clone()),
                    )
                    .child(
                        div()
                            .text_color(color)
                            .child(header_text(state, &self.page.label)),
                    ),
            )
            .children(message.map(|m| div().text_size(px(12.5)).text_color(muted).child(m)))
            .into_any_element()
    }

    /// A section: a rule, its title line, its rows.
    fn section(&self, title: AnyElement, rows: Vec<AnyElement>, cx: &App) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .pt(px(12.))
            .border_t_1()
            .border_color(cx.theme().colors.border)
            .child(title)
            .children(rows)
            .into_any_element()
    }

    fn title(text: &'static str) -> AnyElement {
        div()
            .font_weight(FontWeight::MEDIUM)
            .child(text)
            .into_any_element()
    }

    fn problems(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.page.problems.is_empty() && self.page.notes.is_empty() {
            return None;
        }
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let mut rows: Vec<AnyElement> = self
            .page
            .problems
            .iter()
            .enumerate()
            .map(|(i, problem)| {
                div()
                    .id(("health-problem", i))
                    .debug_selector(move || format!("health-problem:{i}"))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .text_color(c.warning.color)
                    .child(format!("▲ {}", problem.text))
                    .when_some(problem.target.clone(), |d, target| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(c.ghost_element_hover))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ServerHealthEvent::Open(target.clone()))
                            }))
                    })
                    .into_any_element()
            })
            .collect();
        rows.extend(self.page.notes.iter().map(|note| {
            div()
                .px(px(6.))
                .text_size(px(12.5))
                .text_color(c.text_muted)
                .child(note.clone())
                .into_any_element()
        }));
        Some(self.section(Self::title("Problems"), rows, cx))
    }

    fn nodes(&self, server: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        let cell = |width: f32| div().flex_none().w(px(width)).font_features(tabular());
        let title = div()
            .flex()
            .items_baseline()
            .px(px(6.))
            .gap(px(12.))
            .child(div().flex_1().child(Self::title("Nodes")))
            .child(cell(BAR_COLUMN).text_color(muted).child("CPU"))
            .child(cell(BAR_COLUMN).text_color(muted).child("Memory"))
            .child(cell(UPTIME_COLUMN).text_color(muted).child("Uptime"))
            .into_any_element();
        let rows =
            self.page
                .nodes
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let key = RowKey::Node {
                        server: server.to_owned(),
                        node: row.node.clone(),
                    };
                    let name = row.node.clone();
                    let dot = if row.online {
                        c.status_online
                    } else {
                        c.status_offline
                    };
                    let figures: Vec<AnyElement> = if row.online {
                        vec![
                            usage(row.cpu, c.meter_fill, c),
                            usage(row.mem, c.meter_fill, c),
                            cell(UPTIME_COLUMN)
                                .text_color(muted)
                                .children(row.uptime.clone())
                                .into_any_element(),
                        ]
                    } else {
                        vec![div().text_color(muted).child("offline").into_any_element()]
                    };
                    div()
                        .id(("health-node", i))
                        .debug_selector(move || format!("health-node:{name}"))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(c.ghost_element_hover))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .overflow_hidden()
                                .child(div().flex_none().size(px(8.)).rounded_full().bg(dot))
                                .child(div().whitespace_nowrap().child(row.node.clone())),
                        )
                        .children(figures)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ServerHealthEvent::Open(key.clone()))
                        }))
                        .into_any_element()
                })
                .collect();
        self.section(title, rows, cx)
    }
}

impl Focusable for ServerHealth {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ServerHealth {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let server = self.data.read(cx).server.clone();
        let unreachable = matches!(self.page.header, HeaderState::Unreachable { .. });
        let quorum = self.page.quorum.clone().map(|line| {
            div()
                .debug_selector(|| "health-quorum".into())
                .px(px(6.))
                .text_size(px(12.5))
                .text_color(c.text_muted)
                .font_features(tabular())
                .child(line)
        });
        let body = div()
            .id("server-health-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            // Fades the whole stale page; no role is an element opacity.
            .when(unreachable, |d| d.opacity(STALE_OPACITY))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .pb(px(16.))
                    .children(self.problems(cx))
                    .child(self.nodes(&server, cx))
                    .children(quorum),
            );
        div()
            .id("server-health")
            .key_context(SERVER_HEALTH_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|v, _: &Refresh, _, cx| v.refresh(cx)))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(16.))
            .bg(c.editor_background)
            .text_color(c.text)
            .text_size(px(13.))
            .child(self.header(cx))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, status: &str, cpu: f64, mem: u64, uptime: u64) -> Resource {
        Resource::Node {
            node: name.into(),
            status: status.into(),
            cpu: Some(cpu),
            maxcpu: Some(8),
            mem: Some(mem),
            maxmem: Some(100),
            uptime: Some(uptime),
        }
    }

    #[test]
    fn node_rows_sorted_offline_without_figures() {
        let resources = vec![
            node("pve2", "offline", 0.5, 50, 100),
            Resource::Other,
            node("pve1", "online", 0.414, 72, 12 * 86_400 + 5),
        ];
        assert_eq!(
            node_rows(&resources),
            vec![
                NodeRow {
                    node: "pve1".into(),
                    online: true,
                    cpu: Some(41),
                    mem: Some(72),
                    uptime: Some("12d".into()),
                },
                NodeRow {
                    node: "pve2".into(),
                    online: false,
                    cpu: None,
                    mem: None,
                    uptime: None,
                },
            ]
        );
    }

    #[test]
    fn online_node_without_figures() {
        let resources = vec![Resource::Node {
            node: "pve1".into(),
            status: "online".into(),
            cpu: None,
            maxcpu: None,
            mem: Some(5),
            maxmem: Some(0),
            uptime: None,
        }];
        let rows = node_rows(&resources);
        assert_eq!(
            (rows[0].cpu, rows[0].mem, rows[0].uptime.clone()),
            (None, None, None)
        );
    }

    #[test]
    fn access_notes() {
        assert_eq!(access_note("pve1", &DiskAccess::Ok), None);
        assert_eq!(
            access_note("pve1", &DiskAccess::Denied).as_deref(),
            Some("Disk health unavailable: the API token can't read disks on pve1")
        );
        assert_eq!(
            access_note("pve2", &DiskAccess::Error("timed out".into())).as_deref(),
            Some("Disk health unavailable on pve2: timed out")
        );
    }
}
