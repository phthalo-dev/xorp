//! A guest's overview as drawn: [`GuestDetail`], the shell every section
//! sits in.
//!
//! - A header: the guest's name, VMID, VM or Container, its node and a
//!   status dot.
//! - A segmented switch between the sections, Summary (the default),
//!   Config, Snapshots and Charts; ⌥1 ⌥2 ⌥3 ⌥4 switch too. Config and
//!   Snapshots load when first shown ([`DetailData::want`]); ⌘⇧R loads
//!   everything again. Charts' history polls only while the tab is visible
//!   and Charts is selected.
//! - Below it the section's body ([`GuestDetail::section_body`]), dimmed
//!   with an `Updated {hh:mm}` stamp while the server's data is stale; a
//!   guest that no longer exists shows only the copy table's text instead.
//!
//! The view re-renders when its [`DetailData`] notifies, or when its
//! server's data changes (a rename).

use std::net::IpAddr;
use std::time::SystemTime;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder, px,
};
use proxmox_api::{GuestKind, Timeframe};

use crate::charts::node_view::on_range_keys;
use crate::guest_detail::charts::ChartsSection;
use crate::guest_detail::config::ConfigSection;
use crate::guest_detail::snapshots::SnapshotsSection;
use crate::guest_detail::{DetailData, DetailKind};
use crate::keymap::{
    CHART_RANGE_CONTEXT, DetailCharts, DetailConfig, DetailSnapshots, DetailSummary,
    GUEST_DETAIL_CONTEXT, Refresh,
};
use crate::servers::{Servers, ServersEvent};
use crate::sidebar::local_hh_mm;
use crate::theme::{ActiveThemeExt, TerminalTheme};

/// How much a stale tab's content is dimmed.
const STALE_OPACITY: f32 = 0.55;

/// An overview's section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Summary,
    Config,
    Snapshots,
    Charts,
}

impl Section {
    pub const ALL: [Section; 4] = [
        Section::Summary,
        Section::Config,
        Section::Snapshots,
        Section::Charts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Summary => "Summary",
            Section::Config => "Config",
            Section::Snapshots => "Snapshots",
            Section::Charts => "Charts",
        }
    }

    /// Its key in the switch: ⌥1 ⌥2 ⌥3 ⌥4.
    pub fn key_hint(self) -> &'static str {
        match self {
            Section::Summary => "⌥1",
            Section::Config => "⌥2",
            Section::Snapshots => "⌥3",
            Section::Charts => "⌥4",
        }
    }

    /// The data it needs loaded when first shown, beyond what always polls.
    pub fn wants(self) -> Option<DetailKind> {
        match self {
            Section::Summary | Section::Charts => None,
            Section::Config => Some(DetailKind::Config),
            Section::Snapshots => Some(DetailKind::Snapshots),
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// An overview's label: the guest's name, else its VMID.
pub fn detail_label(servers: &Servers, server: &str, vmid: u32) -> String {
    servers
        .guest_name(server, vmid)
        .unwrap_or_else(|| vmid.to_string())
}

/// The text a tab shows for a guest that no longer exists.
pub fn gone_text(vmid: u32, server_label: &str) -> String {
    format!("Guest {vmid} no longer exists on {server_label}.")
}

/// A stale tab's stamp: when anything was last fetched.
pub fn updated_text(at: SystemTime) -> String {
    format!("Updated {}", local_hh_mm(at))
}

/// What the tab asks of the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestDetailEvent {
    /// SSH to the guest; at this address first, if one was clicked.
    Ssh(Option<IpAddr>),
    /// "Log in as {user}…".
    LoginAs,
    /// "Set SSH address…".
    SetAddress,
    /// "Shell (pct enter)", a container's: as the menu item.
    PctEnter,
}

/// One guest's overview.
pub struct GuestDetail {
    pub(super) data: Entity<DetailData>,
    pub(super) servers: Entity<Servers>,
    section: Section,
    /// Each section has been shown since the tab opened.
    shown: [bool; 4],
    focus_handle: FocusHandle,
    /// Summary lists every address, hidden ones too.
    pub(super) show_all: bool,
    /// The address just copied, said so until the task clears it.
    pub(super) copied: Option<(IpAddr, Task<()>)>,
    /// The Config section, made when first shown.
    config: Option<Entity<ConfigSection>>,
    /// The Snapshots section, made when first shown.
    snapshots: Option<Entity<SnapshotsSection>>,
    /// The Charts section, made when first shown.
    charts: Option<Entity<ChartsSection>>,
    _data_observe: Subscription,
    _servers_events: Subscription,
}

impl GuestDetail {
    /// The tab over `data`, on Summary.
    pub fn new(servers: Entity<Servers>, data: Entity<DetailData>, cx: &mut Context<Self>) -> Self {
        // Its visibility decides whether Charts' history polls.
        let data_observe = cx.observe(&data, |this, _, cx| {
            this.sync_history(cx);
            cx.notify();
        });
        let server = data.read(cx).server.clone();
        // A rename, or the server's label, changes the header or the gone
        // text.
        let servers_events = cx.subscribe(&servers, move |_, _, event, cx| {
            if matches!(event, ServersEvent::Changed(id) if *id == server) {
                cx.notify();
            }
        });
        let mut shown = [false; 4];
        shown[Section::Summary.index()] = true;
        // Summary, shown first, lists the config's static addresses when
        // there are no live ones.
        data.update(cx, |d, cx| d.want(DetailKind::Config, cx));
        GuestDetail {
            data,
            servers,
            section: Section::Summary,
            shown,
            focus_handle: cx.focus_handle(),
            show_all: false,
            copied: None,
            config: None,
            snapshots: None,
            charts: None,
            _data_observe: data_observe,
            _servers_events: servers_events,
        }
    }

    /// The tab's data: what the sections draw, and its visibility.
    pub fn data(&self) -> &Entity<DetailData> {
        &self.data
    }

    pub fn section(&self) -> Section {
        self.section
    }

    /// Shows `section`; the first time Config or Snapshots is shown, its
    /// data is wanted.
    pub fn show_section(&mut self, section: Section, cx: &mut Context<Self>) {
        let first = !std::mem::replace(&mut self.shown[section.index()], true);
        if section == Section::Config && self.config.is_none() {
            let (servers, data) = (self.servers.clone(), self.data.clone());
            self.config = Some(cx.new(|cx| ConfigSection::new(servers, data, cx)));
        }
        if section == Section::Snapshots && self.snapshots.is_none() {
            let (servers, data) = (self.servers.clone(), self.data.clone());
            self.snapshots = Some(cx.new(|cx| SnapshotsSection::new(servers, data, cx)));
        }
        if section == Section::Charts && self.charts.is_none() {
            let (servers, data) = (self.servers.clone(), self.data.clone());
            self.charts = Some(cx.new(|cx| ChartsSection::new(servers, &data, cx)));
        }
        if let (true, Some(kind)) = (first, section.wants()) {
            self.data.update(cx, |d, cx| d.want(kind, cx));
        }
        if section != self.section {
            self.section = section;
            cx.notify();
        }
        self.sync_history(cx);
    }

    /// ⌘⇧R: everything again; on Charts, its history too.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.data.update(cx, |d, cx| d.refresh_all(cx));
        if let (Section::Charts, Some(charts)) = (self.section, &self.charts) {
            let history = charts.read(cx).history().clone();
            history.update(cx, |h, cx| h.refresh_all(cx));
        }
    }

    fn header(&self, cx: &App) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let data = self.data.read(cx);
        let servers = self.servers.read(cx);
        let name = servers
            .guest_name(&data.server, data.vmid)
            .unwrap_or_else(|| format!("Guest {}", data.vmid));
        let kind = match data.kind {
            GuestKind::Qemu => "VM",
            GuestKind::Lxc => "Container",
        };
        let mut facts = vec![data.vmid.to_string(), kind.to_owned()];
        if !data.node.is_empty() {
            facts.push(data.node.clone());
        }
        let muted = theme.ansi[8];
        let dot = if data.gone {
            muted.opacity(0.5)
        } else if data.running() {
            theme.ansi[2]
        } else {
            muted
        };
        let stamp = (data.stale() && !data.gone)
            .then(|| data.fetched_at.iter().flatten().max().copied())
            .flatten()
            .map(updated_text);
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .child(div().size(px(8.)).rounded_full().bg(dot))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(name),
            )
            .child(div().text_color(muted).child(facts.join(" · ")))
            .child(div().flex_1())
            .children(stamp.map(|text| div().text_size(px(12.)).text_color(muted).child(text)))
            .into_any_element()
    }

    fn switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let muted = theme.ansi[8];
        div()
            .flex()
            .flex_none()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(6.))
            .bg(theme.selection.opacity(0.4))
            .text_size(px(12.5))
            .children(Section::ALL.into_iter().map(|section| {
                let active = section == self.section;
                div()
                    .id(("detail-section", section.index()))
                    .px(px(12.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .flex()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_color(if active { theme.foreground } else { muted })
                    .when(active, |d| {
                        d.bg(theme.background).font_weight(FontWeight::MEDIUM)
                    })
                    .child(section.label())
                    .child(div().text_color(muted).child(section.key_hint()))
                    .on_click(cx.listener(move |view, _, _, cx| view.show_section(section, cx)))
            }))
            .into_any_element()
    }

    /// The Config section, once it has been shown.
    pub fn config(&self) -> Option<&Entity<ConfigSection>> {
        self.config.as_ref()
    }

    /// The Snapshots section, once it has been shown.
    pub fn snapshots(&self) -> Option<&Entity<SnapshotsSection>> {
        self.snapshots.as_ref()
    }

    /// The Charts section, once it has been shown.
    pub fn charts(&self) -> Option<&Entity<ChartsSection>> {
        self.charts.as_ref()
    }

    /// `1`…`5` on Charts: its range.
    fn set_chart_range(&mut self, range: Timeframe, cx: &mut Context<Self>) {
        if let Some(charts) = &self.charts {
            charts.update(cx, |c, cx| c.set_range(range, cx));
        }
    }

    /// Charts' history polls only while the tab is visible and Charts is
    /// selected.
    fn sync_history(&mut self, cx: &mut Context<Self>) {
        let Some(charts) = &self.charts else {
            return;
        };
        let visible = self.section == Section::Charts && self.data.read(cx).visible;
        let history = charts.read(cx).history().clone();
        history.update(cx, |h, cx| h.set_visible(visible, cx));
    }

    /// The shown section's body.
    pub fn section_body(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let text = match self.section {
            Section::Summary => return self.summary_body(cx),
            Section::Config => match &self.config {
                Some(config) => return config.clone().into_any_element(),
                None => "Config",
            },
            Section::Snapshots => match &self.snapshots {
                Some(snapshots) => return snapshots.clone().into_any_element(),
                None => "Snapshots",
            },
            Section::Charts => match &self.charts {
                Some(charts) => return charts.clone().into_any_element(),
                None => "Charts",
            },
        };
        div()
            .text_color(theme.ansi[8])
            .child(text)
            .into_any_element()
    }

    fn gone_body(&self, cx: &App) -> AnyElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let data = self.data.read(cx);
        let label = self
            .servers
            .read(cx)
            .state(&data.server)
            .map(|s| s.config.label.clone())
            .unwrap_or_else(|| data.server.clone());
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_color(theme.foreground)
            .child(gone_text(data.vmid, &label))
            .into_any_element()
    }
}

impl EventEmitter<GuestDetailEvent> for GuestDetail {}

impl Focusable for GuestDetail {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for GuestDetail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = TerminalTheme::from_theme(cx.theme());
        let (gone, stale) = {
            let data = self.data.read(cx);
            (data.gone, data.stale())
        };
        let header = self.header(cx);
        let content = if gone {
            self.gone_body(cx)
        } else {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(12.))
                .when(stale, |d| d.opacity(STALE_OPACITY))
                .child(self.switch(cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.section_body(window, cx)),
                )
                .into_any_element()
        };
        // The range keys only while Charts is shown.
        let context = if self.section == Section::Charts {
            format!("{GUEST_DETAIL_CONTEXT} {CHART_RANGE_CONTEXT}")
        } else {
            GUEST_DETAIL_CONTEXT.to_owned()
        };
        let root = div()
            .id("guest-detail")
            .key_context(context.as_str())
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|v, _: &DetailSummary, _, cx| v.show_section(Section::Summary, cx)),
            )
            .on_action(
                cx.listener(|v, _: &DetailConfig, _, cx| v.show_section(Section::Config, cx)),
            )
            .on_action(
                cx.listener(|v, _: &DetailSnapshots, _, cx| v.show_section(Section::Snapshots, cx)),
            )
            .on_action(
                cx.listener(|v, _: &DetailCharts, _, cx| v.show_section(Section::Charts, cx)),
            )
            .on_action(cx.listener(|v, _: &Refresh, _, cx| v.refresh(cx)));
        on_range_keys(root, cx, Self::set_chart_range)
            .size_full()
            .flex()
            .flex_col()
            .gap(px(14.))
            .p(px(16.))
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .child(header)
            .child(content)
    }
}
