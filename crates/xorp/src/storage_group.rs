//! A node's "Storage" folder page: every pool on the node, one clickable
//! row each (name, type, status, a usage bar and the figures); a click
//! selects the pool. A pool at [`FULL_PCT`] or more is drawn amber, as the
//! server page lists it. Built from the server's resources when they
//! change; it fetches nothing of its own.

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::Resource;

use crate::charts::node_view::{bytes, tabular};
use crate::health::problems::{FULL_PCT, used_pct};
use crate::servers::{Servers, ServersEvent};
use crate::theme::TerminalTheme;
use crate::tree::RowKey;

/// Cells in a usage bar.
const BAR_CELLS: u64 = 10;
/// Widths of the type, status and figures columns.
const TYPE_COLUMN: f32 = 72.;
const STATUS_COLUMN: f32 = 84.;
const USAGE_COLUMN: f32 = 300.;

// ---- copy ----

/// One pool on the node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolRow {
    pub storage: String,
    pub plugintype: String,
    pub status: String,
    pub used: Option<u64>,
    pub total: Option<u64>,
}

/// The pools on `node`, sorted by name.
pub fn pool_rows(resources: &[Resource], node: &str) -> Vec<PoolRow> {
    let mut rows: Vec<PoolRow> = resources
        .iter()
        .filter_map(|r| match r {
            Resource::Storage {
                node: n,
                storage,
                plugintype,
                disk,
                maxdisk,
                status,
            } if n == node => Some(PoolRow {
                storage: storage.clone(),
                plugintype: plugintype.clone().unwrap_or_default(),
                status: status.clone().unwrap_or_default(),
                used: *disk,
                total: *maxdisk,
            }),
            _ => None,
        })
        .collect();
    rows.sort_by(|a, b| a.storage.cmp(&b.storage));
    rows
}

/// `93.0 GiB / 100.0 GiB  93%`; `—` when either figure is missing.
pub fn usage_text(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total, used_pct(used, total)) {
        (Some(used), Some(total), Some(pct)) => {
            format!("{} / {}  {pct}%", bytes(used as f64), bytes(total as f64))
        }
        _ => "—".to_owned(),
    }
}

/// The pool is at [`FULL_PCT`] or more.
pub fn warn(used: Option<u64>, total: Option<u64>) -> bool {
    used_pct(used, total).is_some_and(|p| p >= FULL_PCT)
}

/// `▇▇▇░░░░░░░`: [`BAR_CELLS`] cells, each a tenth, rounded; empty
/// without a figure.
fn bar(used: Option<u64>, total: Option<u64>) -> String {
    let pct = used_pct(used, total).unwrap_or(0);
    let filled = ((pct * BAR_CELLS + 50) / 100).min(BAR_CELLS) as usize;
    format!(
        "{}{}",
        "▇".repeat(filled),
        "░".repeat(BAR_CELLS as usize - filled)
    )
}

// ---- the view ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageGroupEvent {
    /// A pool row was clicked: select this row.
    Open(RowKey),
}

/// One node's storage page.
pub struct StorageGroup {
    servers: Entity<Servers>,
    server: String,
    node: String,
    focus_handle: FocusHandle,
    theme: TerminalTheme,
    rows: Vec<PoolRow>,
    _sub: Subscription,
}

impl EventEmitter<StorageGroupEvent> for StorageGroup {}

impl StorageGroup {
    pub fn new(
        servers: Entity<Servers>,
        server: String,
        node: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let mine = server.clone();
        let sub = cx.subscribe(&servers, move |this, _, event, cx| {
            if matches!(event, ServersEvent::Changed(id) if *id == mine) {
                this.rebuild(cx);
            }
        });
        let mut view = StorageGroup {
            servers,
            server,
            node,
            focus_handle: cx.focus_handle(),
            theme: TerminalTheme::default_dark(),
            rows: Vec::new(),
            _sub: sub,
        };
        view.rows = view.build(cx);
        view
    }

    fn build(&self, cx: &App) -> Vec<PoolRow> {
        self.servers
            .read(cx)
            .state(&self.server)
            .map_or_else(Vec::new, |s| pool_rows(&s.resources, &self.node))
    }

    /// Rebuilds the rows; redraws only if they changed.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let rows = self.build(cx);
        if rows != self.rows {
            self.rows = rows;
            cx.notify();
        }
    }

    fn pool_row(&self, i: usize, row: &PoolRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let muted = theme.ansi[8];
        let key = RowKey::Storage {
            server: self.server.clone(),
            node: self.node.clone(),
            storage: row.storage.clone(),
        };
        let name = row.storage.clone();
        let usage = if warn(row.used, row.total) {
            theme.ansi[3]
        } else {
            theme.foreground
        };
        let cell = |width: f32| div().flex_none().w(px(width)).font_features(tabular());
        div()
            .id(("pool-row", i))
            .debug_selector(move || format!("pool-row:{name}"))
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(6.))
            .py(px(2.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(theme.selection.opacity(0.4)))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(row.storage.clone()),
            )
            .child(
                cell(TYPE_COLUMN)
                    .text_color(muted)
                    .child(row.plugintype.clone()),
            )
            .child(
                cell(STATUS_COLUMN)
                    .text_color(muted)
                    .child(row.status.clone()),
            )
            .child(
                cell(USAGE_COLUMN)
                    .flex()
                    .gap(px(10.))
                    .text_color(usage)
                    .child(bar(row.used, row.total))
                    .child(usage_text(row.used, row.total)),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(StorageGroupEvent::Open(key.clone()))))
            .into_any_element()
    }
}

impl Focusable for StorageGroup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StorageGroup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = self.theme.ansi[8];
        let rows: Vec<AnyElement> = self
            .rows
            .clone()
            .iter()
            .enumerate()
            .map(|(i, row)| self.pool_row(i, row, cx))
            .collect();
        div()
            .id("storage-group")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(16.))
            .bg(self.theme.background)
            .text_color(self.theme.foreground)
            .text_size(px(13.))
            .child(
                div()
                    .debug_selector(|| "storage-group-header".into())
                    .flex()
                    .items_baseline()
                    .gap(px(14.))
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("Storage on {}", self.node)),
                    ),
            )
            .child(
                div()
                    .id("storage-group-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(rows)
                    .when(self.rows.is_empty(), |d| {
                        d.child(div().px(px(6.)).text_color(muted).child("No storage"))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proxmox_api::Resource;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn pool(node: &str, storage: &str) -> Resource {
        Resource::Storage {
            node: node.into(),
            storage: storage.into(),
            plugintype: Some("dir".into()),
            disk: Some(GIB),
            maxdisk: Some(10 * GIB),
            status: Some("available".into()),
        }
    }

    #[test]
    fn pool_rows_for_node() {
        let resources = vec![
            pool("pve1", "zfs"),
            pool("pve2", "other"),
            pool("pve1", "local"),
            Resource::Other,
        ];
        let rows = pool_rows(&resources, "pve1");
        let names: Vec<&str> = rows.iter().map(|r| r.storage.as_str()).collect();
        assert_eq!(names, ["local", "zfs"]);
        assert_eq!(rows[0].plugintype, "dir");
        assert_eq!(rows[0].status, "available");
        assert_eq!(rows[0].used, Some(GIB));
        assert_eq!(rows[0].total, Some(10 * GIB));
    }

    #[test]
    fn usage_text_formats() {
        assert_eq!(
            usage_text(Some(93 * GIB), Some(100 * GIB)),
            "93.0 GiB / 100 GiB  93%"
        );
        assert_eq!(usage_text(Some(GIB), None), "—");
        assert_eq!(usage_text(None, Some(GIB)), "—");
    }

    #[test]
    fn warn_at_ninety() {
        assert!(warn(Some(90), Some(100)));
        assert!(!warn(Some(89), Some(100)));
        assert!(!warn(None, Some(100)));
        assert!(!warn(Some(90), Some(0)));
    }
}
