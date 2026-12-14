//! A node's "Storage" folder page: every pool on the node, one clickable
//! row each (name, type, status, a drawn usage bar, the figures and the
//! percentage) under a header row; a click
//! selects the pool. A pool at [`FULL_PCT`] or more is drawn amber, as the
//! server page lists it. Built from the server's resources when they
//! change; it fetches nothing of its own.

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::Resource;

use crate::charts::node_view::{bytes, tabular};
use crate::health::problems::{FULL_PCT, used_pct};
use crate::meter::{fraction, meter};
use crate::servers::{Servers, ServersEvent};
use crate::theme::ActiveThemeExt;
use crate::theme::resolve::ThemeColors;
use crate::tree::RowKey;

/// Widths of the type, status, bar, figures and percentage columns.
const TYPE_COLUMN: f32 = 72.;
const STATUS_COLUMN: f32 = 84.;
const BAR_COLUMN: f32 = 160.;
const SIZE_COLUMN: f32 = 150.;
const PCT_COLUMN: f32 = 40.;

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

/// `93.0 GiB / 100 GiB`; `—` when either figure is missing.
pub fn size_text(used: Option<u64>, total: Option<u64>) -> String {
    match (used, total, used_pct(used, total)) {
        (Some(used), Some(total), Some(_)) => {
            format!("{} / {}", bytes(used as f64), bytes(total as f64))
        }
        _ => "—".to_owned(),
    }
}

/// `93%` for a pool's [`used_pct`] (rounded down, as the server page's
/// problems are); empty without one.
pub fn pct_text(pct: Option<u64>) -> String {
    pct.map_or_else(String::new, |p| format!("{p}%"))
}

/// A pool's [`used_pct`] is [`FULL_PCT`] or more.
pub fn warn(pct: Option<u64>) -> bool {
    pct.is_some_and(|p| p >= FULL_PCT)
}

/// The usage bar's fill for a pool `pct` full: the warning colour at
/// [`FULL_PCT`] or more.
fn bar_fill(pct: u64, colors: &ThemeColors) -> Hsla {
    if pct >= FULL_PCT {
        colors.meter_warning
    } else {
        colors.meter_fill
    }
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

    /// The muted titles over the columns, lined up with the rows.
    fn column_titles(&self, cx: &App) -> AnyElement {
        let cell = |width: f32| div().flex_none().w(px(width));
        div()
            .flex()
            .gap(px(12.))
            .px(px(6.))
            .text_size(px(12.))
            .text_color(cx.theme().colors.text_muted)
            .child(div().flex_1().child("Name"))
            .child(cell(TYPE_COLUMN).child("Type"))
            .child(cell(STATUS_COLUMN).child("Status"))
            .child(cell(BAR_COLUMN).child("Usage"))
            .child(cell(SIZE_COLUMN + 12. + PCT_COLUMN))
            .into_any_element()
    }

    fn pool_row(&self, i: usize, row: &PoolRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        let key = RowKey::Storage {
            server: self.server.clone(),
            node: self.node.clone(),
            storage: row.storage.clone(),
        };
        let name = row.storage.clone();
        let pct = used_pct(row.used, row.total);
        let fill = bar_fill(pct.unwrap_or(0), c);
        let pct_color = if warn(pct) { c.warning.color } else { c.text };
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
            .hover(|s| s.bg(c.ghost_element_hover))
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
            .child(cell(BAR_COLUMN).flex().items_center().child(meter(
                fraction(row.used, row.total).unwrap_or(0.),
                BAR_COLUMN,
                fill,
                c.meter_track,
            )))
            .child(
                cell(SIZE_COLUMN)
                    .flex()
                    .justify_end()
                    .text_color(muted)
                    .child(size_text(row.used, row.total)),
            )
            .child(
                cell(PCT_COLUMN)
                    .flex()
                    .justify_end()
                    .text_color(pct_color)
                    .child(pct_text(pct)),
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
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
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
            .bg(c.editor_background)
            .text_color(c.text)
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
                    .when(!self.rows.is_empty(), |d| d.child(self.column_titles(cx)))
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
    fn usage_texts() {
        assert_eq!(
            size_text(Some(93 * GIB), Some(100 * GIB)),
            "93.0 GiB / 100 GiB"
        );
        assert_eq!(size_text(Some(GIB), None), "—");
        assert_eq!(size_text(None, Some(GIB)), "—");
        assert_eq!(pct_text(used_pct(Some(93 * GIB), Some(100 * GIB))), "93%");
        assert_eq!(pct_text(used_pct(Some(GIB), None)), "");
    }

    #[test]
    fn warn_at_ninety() {
        assert!(warn(used_pct(Some(90), Some(100))));
        assert!(!warn(used_pct(Some(89), Some(100))));
        assert!(!warn(used_pct(None, Some(100))));
        assert!(!warn(used_pct(Some(90), Some(0))));
    }

    #[test]
    fn warn_bar_uses_meter_warning() {
        let colors = &crate::theme::resolve::xorp_dark().colors;
        assert_eq!(bar_fill(93, colors), colors.meter_warning);
        assert_eq!(bar_fill(90, colors), colors.meter_warning, "the edge");
        assert_eq!(bar_fill(89, colors), colors.meter_fill, "just under");
        assert_eq!(bar_fill(50, colors), colors.meter_fill);
    }
}
