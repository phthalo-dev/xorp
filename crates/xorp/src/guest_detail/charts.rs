//! A guest overview's Charts section (⌥4): the guest's CPU, Memory, Network
//! and Disk I/O over the node overview's ranges.
//!
//! - The range switch ([`range_switch`]); `1`…`5` pick a range too while
//!   the section is shown (the tab adds the `ChartRange` key context).
//! - Four charts stacked in a vertical scroll, each with a header line: its
//!   latest values (against the limit, where there is one).
//!
//! The section owns the guest's [`GuestHistory`]; the tab makes it visible
//! only while the tab is visible **and** this section is selected. Chart
//! data is built when the history changes, never in `render`.

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontFeatures, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window, div, px,
};
use proxmox_api::{GuestRrdRow, Resource, Timeframe};

use crate::charts::chart::{Chart, ChartState, embed};
use crate::charts::data::{GuestHistory, GuestHistoryEvent, RrdRows};
use crate::charts::node_view::{
    Shown, cpu_header, latest, network_header, range_switch, storage_header,
};
use crate::charts::series::{self, ChartData, Unit, format_value};
use crate::guest_detail::DetailData;
use crate::servers::Servers;
use crate::theme::ActiveThemeExt;
use crate::theme::resolve::ThemeColors;

/// The charts' titles, in drawing order.
pub const TITLES: [&str; 4] = ["CPU", "Memory", "Network", "Disk I/O"];

/// `R {read} W {write}`; a missing side shows `–`. Empty with neither.
pub fn disk_io_header(read: Option<f64>, write: Option<f64>) -> String {
    if read.is_none() && write.is_none() {
        return String::new();
    }
    let show =
        |v: Option<f64>| v.map_or_else(|| "–".to_owned(), |v| format_value(v, Unit::BytesPerSec));
    format!("R {} W {}", show(read), show(write))
}

fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// One chart and its header line.
struct Panel {
    title: &'static str,
    header: SharedString,
    chart: Entity<Chart>,
}

impl Panel {
    /// Gives the chart `shown` (built by `build` when there are rows) and
    /// returns what it drew.
    fn show(
        &self,
        shown: &Shown,
        range: Timeframe,
        build: fn(&[GuestRrdRow]) -> ChartData,
        cx: &mut App,
    ) -> Option<ChartData> {
        let (data, state) = match shown {
            Shown::Loading => (None, ChartState::Loading),
            Shown::Error(text) => (None, ChartState::Error(text.clone())),
            Shown::Rows(rows) if rows.is_empty() => (None, ChartState::Empty),
            Shown::Rows(rows) => (rows.guest().map(build), ChartState::Ready),
        };
        self.chart.update(cx, |c, cx| {
            c.set_data(data.clone(), range, cx);
            c.set_state(state, cx);
        });
        data
    }

    fn render(&self, c: &ThemeColors) -> AnyElement {
        let title = self.title;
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
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .child(
                        div()
                            .text_color(c.text_muted)
                            .font_features(tabular())
                            .child(self.header.clone()),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || format!("guest-chart:{title}"))
                    .w_full()
                    .child(embed(&self.chart)),
            )
            .into_any_element()
    }
}

/// The Charts section of one guest's tab.
pub struct ChartsSection {
    history: Entity<GuestHistory>,
    servers: Entity<Servers>,
    /// CPU, Memory, Network, Disk I/O.
    panels: [Panel; 4],
    /// The answer (and range) as last drawn.
    shown: Option<(Timeframe, Shown)>,
    _history_events: Subscription,
    /// Tests: how many times data was built for drawing.
    #[cfg(test)]
    builds: usize,
}

impl ChartsSection {
    /// The section for `data`'s guest; its history starts hidden.
    pub fn new(
        servers: Entity<Servers>,
        data: &Entity<DetailData>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (server, vmid, kind, node) = {
            let d = data.read(cx);
            (d.server.clone(), d.vmid, d.kind, d.node.clone())
        };
        let history = {
            let servers = servers.clone();
            cx.new(|cx| GuestHistory::new(servers, server, vmid, kind, node, cx))
        };
        let events = cx.subscribe(&history, |this, _, event, cx| match event {
            GuestHistoryEvent::Changed => this.refresh(cx),
        });
        let panels = TITLES.map(|title| Panel {
            title,
            header: SharedString::default(),
            chart: cx.new(Chart::new),
        });
        let mut section = ChartsSection {
            history,
            servers,
            panels,
            shown: None,
            _history_events: events,
            #[cfg(test)]
            builds: 0,
        };
        section.refresh(cx);
        section
    }

    /// The guest's history: what the charts draw, and its visibility.
    pub fn history(&self) -> &Entity<GuestHistory> {
        &self.history
    }

    /// Selects `range` (the switch, `1`…`5`).
    pub fn set_range(&mut self, range: Timeframe, cx: &mut Context<Self>) {
        self.history.update(cx, |h, cx| h.set_range(range, cx));
    }

    /// The guest's entry in its server's resources: `(maxcpu, maxmem)`.
    fn guest_limits(&self, cx: &App) -> (Option<f64>, Option<f64>) {
        let history = self.history.read(cx);
        let Some(state) = self.servers.read(cx).state(&history.server) else {
            return (None, None);
        };
        state
            .resources
            .iter()
            .find_map(|r| match r {
                Resource::Guest {
                    vmid,
                    maxcpu,
                    maxmem,
                    ..
                } if *vmid == history.vmid => {
                    Some((maxcpu.map(f64::from), maxmem.map(|m| m as f64)))
                }
                _ => None,
            })
            .unwrap_or((None, None))
    }

    /// Gives each chart the selected range's rows, where they changed, and
    /// rebuilds the header lines.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (range, shown) = {
            let history = self.history.read(cx);
            (history.range, Shown::of(history.rows()))
        };
        if self
            .shown
            .as_ref()
            .is_some_and(|(tf, was)| *tf == range && was.same(&shown))
        {
            return;
        }
        #[cfg(test)]
        {
            self.builds += 1;
        }
        let (max_cpu, max_mem) = self.guest_limits(cx);
        let cores = shown
            .rows()
            .and_then(RrdRows::guest)
            .and_then(|rows| rows.iter().rev().find_map(|r| r.maxcpu))
            .or(max_cpu);
        let builders: [fn(&[GuestRrdRow]) -> ChartData; 4] = [
            series::guest_cpu,
            series::guest_memory,
            series::guest_network,
            series::guest_disk_io,
        ];
        let [cpu, memory, network, disk] =
            [0, 1, 2, 3].map(|i| self.panels[i].show(&shown, range, builders[i], cx));
        let headers = [
            cpu.map(|d| cpu_header(latest(d.series.first()), cores)),
            memory.map(|d| storage_header(latest(d.series.first()), d.limit.or(max_mem))),
            network.map(|d| network_header(latest(d.series.first()), latest(d.series.get(1)))),
            disk.map(|d| disk_io_header(latest(d.series.first()), latest(d.series.get(1)))),
        ];
        for (panel, header) in self.panels.iter_mut().zip(headers) {
            panel.header = header.unwrap_or_default().into();
        }
        self.shown = Some((range, shown));
        cx.notify();
    }

    /// Tests: each chart's title and header line.
    #[cfg(test)]
    pub(crate) fn headers(&self) -> Vec<(String, String)> {
        self.panels
            .iter()
            .map(|p| (p.title.to_owned(), p.header.to_string()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn charts(&self) -> Vec<Entity<Chart>> {
        self.panels.iter().map(|p| p.chart.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn builds(&self) -> usize {
        self.builds
    }
}

impl Render for ChartsSection {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let range = self.history.read(cx).range;
        let switch = range_switch(range, &theme.colors, cx, Self::set_range);
        let panels: Vec<AnyElement> = self
            .panels
            .iter()
            .map(|p| p.render(&theme.colors))
            .collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(switch)
            .child(
                div()
                    .id("guest-charts-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(22.))
                            .pb(px(16.))
                            .children(panels),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_io_header_text() {
        assert_eq!(
            disk_io_header(Some(4_200_000.), Some(800_000.)),
            "R 4.2 MB/s W 800 kB/s"
        );
        assert_eq!(disk_io_header(None, Some(800_000.)), "R – W 800 kB/s");
        assert_eq!(disk_io_header(None, None), "");
    }

    /// The GPUI tests: a running container 101 on pve1 of a canned server.
    mod gpui_tests {
        use std::collections::BTreeMap;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use gpui::{
            AppContext, Entity, Focusable, TestAppContext, VisualTestContext, WindowHandle,
        };
        use proxmox_api::test_support::{
            HttpRequest, HttpServer, Reply, ok, reply, self_signed, serve_http,
        };
        use proxmox_api::tls::Fingerprint;
        use proxmox_api::{GuestKind, MemorySecrets, Resource, SecretStore, Timeframe};

        use crate::guest_detail::{DetailData, DetailKind, GuestDetail, Section};
        use crate::runtime;
        use crate::servers::Servers;
        use crate::settings::{ServerConfig, Settings};

        const GIB: u64 = 1 << 30;

        /// Two rows; the latest has `mem` 1 GiB (in the guest) and `memhost`
        /// 3 GiB (what it costs the host), of 4 GiB.
        fn guest_rrd() -> String {
            format!(
                r#"{{"data":[{{"time":1000,"cpu":0.25,"maxcpu":2,"mem":{g},"memhost":{g2},"maxmem":{g4},"netin":1000,"netout":2000,"diskread":3000,"diskwrite":4000}},{{"time":1060,"cpu":0.5,"maxcpu":2,"mem":{g},"memhost":{g3},"maxmem":{g4},"netin":4200000,"netout":800000,"diskread":1500000,"diskwrite":250000}}]}}"#,
                g = GIB,
                g2 = 2 * GIB,
                g3 = 3 * GIB,
                g4 = 4 * GIB,
            )
        }

        fn answer(rrd: &str, r: &HttpRequest) -> Reply {
            let path = r.target.split('?').next().unwrap_or_default();
            if path.ends_with("/rrddata") {
                ok(rrd)
            } else if path.ends_with("/config") {
                ok(r#"{"data":{"digest":"d1","hostname":"web","cores":2,"memory":4096}}"#)
            } else if path.ends_with("/status/current") {
                ok(r#"{"data":{"status":"running","uptime":60,"cpus":2}}"#)
            } else if path.ends_with("/version") {
                ok(r#"{"data":{"version":"9.0.3","release":"9.0","repoid":"x"}}"#)
            } else if path.ends_with("/cluster/resources") {
                ok(
                    r#"{"data":[{"id":"lxc/101","type":"lxc","node":"pve1","vmid":101,"name":"web","status":"running","template":0,"maxcpu":2,"maxmem":4294967296}]}"#,
                )
            } else if path.ends_with("/cluster/status")
                || path.ends_with("/cluster/tasks")
                || path.ends_with("/snapshot")
                || path.ends_with("/interfaces")
            {
                ok(r#"{"data":[]}"#)
            } else {
                reply("404 Not Found", r#"{"data":null}"#)
            }
        }

        struct Env {
            _dir: tempfile::TempDir,
            server: HttpServer,
            servers: Entity<Servers>,
            data: Entity<DetailData>,
            window: WindowHandle<GuestDetail>,
            view: Entity<GuestDetail>,
        }

        /// The tab, visible and focused, on Summary.
        fn env(cx: &mut TestAppContext) -> Env {
            cx.update(crate::keymap::bind_keys);
            let leaf = self_signed(&["pve.test"]);
            let rrd = guest_rrd();
            let server = runtime::tokio().block_on(serve_http(&leaf, move |r| answer(&rrd, r)));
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
            let guest = Resource::Guest {
                kind: GuestKind::Lxc,
                vmid: 101,
                node: "pve1".into(),
                name: Some("web".into()),
                status: "running".into(),
                template: false,
                cpu: None,
                maxcpu: Some(2),
                mem: None,
                maxmem: Some(4 * GIB),
                memhost: None,
                disk: None,
                maxdisk: None,
                netin: None,
                netout: None,
            };
            servers.update(cx, |s, cx| {
                s.set_client_for_test("s1", cx);
                s.set_resources_for_test("s1", vec![guest], cx);
            });
            let data = {
                let servers = servers.clone();
                cx.new(|cx| {
                    DetailData::new(servers, "s1".into(), 101, GuestKind::Lxc, "pve1".into(), cx)
                })
            };
            data.update(cx, |d, cx| d.set_visible(true, cx));
            let window = {
                let (servers, data) = (servers.clone(), data.clone());
                cx.add_window(|_, cx| GuestDetail::new(servers, data, cx))
            };
            let view = window.root(cx).unwrap();
            let focus = view.read_with(cx, |v, cx| v.focus_handle(cx));
            window
                .update(cx, |_, window, cx| window.focus(&focus, cx))
                .unwrap();
            cx.run_until_parked();
            Env {
                _dir: dir,
                server,
                servers,
                data,
                window,
                view,
            }
        }

        impl Env {
            fn vcx(&self, cx: &TestAppContext) -> VisualTestContext {
                VisualTestContext::from_window(self.window.into(), cx)
            }

            fn count(&self, needle: &str) -> usize {
                self.server
                    .requests()
                    .iter()
                    .filter(|r| r.target.contains(needle))
                    .count()
            }

            fn section(&self, cx: &mut VisualTestContext) -> Section {
                self.view.read_with(cx, |v, _| v.section())
            }

            fn charts(&self, cx: &mut VisualTestContext) -> Option<Entity<super::ChartsSection>> {
                self.view.read_with(cx, |v, _| v.charts().cloned())
            }

            fn stop(self, cx: &mut TestAppContext) {
                self.servers.update(cx, |s, cx| s.remove("s1", cx));
                cx.run_until_parked();
                runtime::tokio().block_on(self.server.stop());
            }
        }

        /// Runs GPUI until `done`, letting real requests on tokio answer.
        fn wait(
            cx: &mut VisualTestContext,
            what: &str,
            mut done: impl FnMut(&mut VisualTestContext) -> bool,
        ) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                cx.run_until_parked();
                if done(cx) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Lets `secs` pass on GPUI's clock, a second at a time, then gives
        /// any request sent a moment to arrive.
        fn pass(cx: &mut VisualTestContext, secs: u64) {
            for _ in 0..secs {
                cx.executor().advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
            }
            std::thread::sleep(Duration::from_millis(100));
            cx.run_until_parked();
        }

        fn headers(env: &Env, cx: &mut VisualTestContext) -> Vec<(String, String)> {
            let charts = env.charts(cx).expect("the Charts section");
            charts.read_with(cx, |c, _| c.headers())
        }

        /// ⌥4 shows Charts, the fourth segment: four charts with their
        /// header lines, from the guest's rrddata.
        #[test]
        fn alt_4_opens_charts() {
            let mut cx = TestAppContext::single();
            let env = env(&mut cx);
            let mut vcx = env.vcx(&cx);
            assert_eq!(Section::ALL.len(), 4);
            assert_eq!(Section::Charts.label(), "Charts");
            assert_eq!(Section::Charts.key_hint(), "⌥4");
            vcx.simulate_keystrokes("alt-4");
            assert_eq!(env.section(&mut vcx), Section::Charts);
            wait(&mut vcx, "the charts' headers", |cx| {
                env.charts(cx)
                    .is_some_and(|c| c.read_with(cx, |c, _| !c.headers()[0].1.is_empty()))
            });
            assert_eq!(
                headers(&env, &mut vcx),
                [
                    ("CPU".to_owned(), "50% of 2 cores".to_owned()),
                    ("Memory".to_owned(), "3.0 GiB / 4.0 GiB".to_owned()),
                    ("Network".to_owned(), "↓ 4.2 MB/s ↑ 800 kB/s".to_owned()),
                    ("Disk I/O".to_owned(), "R 1.5 MB/s W 250 kB/s".to_owned()),
                ]
            );
            vcx.update(|window, cx| {
                window.draw(cx).clear(cx);
            });
            let charts = env.charts(&mut vcx).unwrap();
            for chart in charts.read_with(&vcx, |c, _| c.charts()) {
                assert!(chart.read_with(&vcx, |c, _| c.renders()) > 0, "drawn");
            }
            env.stop(&mut cx);
        }

        /// rrddata is asked for only after ⌥4, and no longer once ⌥1 is
        /// pressed or the tab is hidden.
        #[test]
        fn charts_poll_only_when_section_selected() {
            let mut cx = TestAppContext::single();
            let env = env(&mut cx);
            let mut vcx = env.vcx(&cx);
            pass(&mut vcx, 600);
            assert_eq!(env.count("rrddata"), 0, "not on Summary");

            vcx.simulate_keystrokes("alt-4");
            wait(&mut vcx, "the first rrddata", |_| env.count("rrddata") == 1);
            assert_eq!(env.count("/nodes/pve1/lxc/101/rrddata?timeframe=day"), 1);
            // Day reloads every 5 min while shown.
            pass(&mut vcx, 300);
            wait(&mut vcx, "the reload", |_| env.count("rrddata") == 2);

            vcx.simulate_keystrokes("alt-1");
            pass(&mut vcx, 1200);
            assert_eq!(env.count("rrddata"), 2, "not after ⌥1");

            // Back on Charts: what is due again.
            vcx.simulate_keystrokes("alt-4");
            wait(&mut vcx, "the reload on Charts", |_| {
                env.count("rrddata") == 3
            });

            // The tab hidden, still on Charts: nothing.
            env.data.update(&mut vcx, |d, cx| d.set_visible(false, cx));
            let history = env
                .charts(&mut vcx)
                .unwrap()
                .read_with(&vcx, |c, _| c.history().clone());
            assert!(!history.read_with(&vcx, |h, _| h.visible));
            pass(&mut vcx, 1200);
            assert_eq!(env.count("rrddata"), 3, "not while hidden");

            // Shown again: it polls again.
            env.data.update(&mut vcx, |d, cx| d.set_visible(true, cx));
            assert!(history.read_with(&vcx, |h, _| h.visible));
            env.stop(&mut cx);
        }

        /// Memory is the host-side figure (`memhost`), not the in-guest
        /// `mem`, against `maxmem`.
        #[test]
        fn guest_memory_uses_memhost() {
            let mut cx = TestAppContext::single();
            let env = env(&mut cx);
            let mut vcx = env.vcx(&cx);
            env.view
                .update(&mut vcx, |v, cx| v.show_section(Section::Charts, cx));
            wait(&mut vcx, "the memory header", |cx| {
                env.charts(cx)
                    .is_some_and(|c| c.read_with(cx, |c, _| !c.headers()[1].1.is_empty()))
            });
            assert_eq!(headers(&env, &mut vcx)[1].1, "3.0 GiB / 4.0 GiB");
            env.stop(&mut cx);
        }

        /// `1`…`5` pick a range on Charts; ⌘⇧R reloads the history too.
        #[test]
        fn range_keys_and_refresh_on_charts() {
            let mut cx = TestAppContext::single();
            let env = env(&mut cx);
            let mut vcx = env.vcx(&cx);
            vcx.simulate_keystrokes("alt-4");
            wait(&mut vcx, "the first rrddata", |_| env.count("rrddata") == 1);
            let charts = env.charts(&mut vcx).unwrap();
            let history = charts.read_with(&vcx, |c, _| c.history().clone());
            assert_eq!(history.read_with(&vcx, |h, _| h.range), Timeframe::Day);
            vcx.simulate_keystrokes("1");
            assert_eq!(history.read_with(&vcx, |h, _| h.range), Timeframe::Hour);
            wait(&mut vcx, "the hour rrddata", |_| {
                env.count("timeframe=hour") == 1
            });
            vcx.simulate_keystrokes("5");
            assert_eq!(history.read_with(&vcx, |h, _| h.range), Timeframe::Year);
            wait(&mut vcx, "the year rrddata", |_| {
                env.count("timeframe=year") == 1
            });
            wait(&mut vcx, "the year answer", |cx| {
                !history.read_with(cx, |h, _| h.loading())
            });
            let builds = charts.read_with(&vcx, |c, _| c.builds());
            vcx.simulate_keystrokes("cmd-shift-r");
            wait(&mut vcx, "the refresh", |_| {
                env.count("timeframe=year") == 2
            });
            // The same answer again: nothing rebuilt.
            vcx.run_until_parked();
            assert_eq!(charts.read_with(&vcx, |c, _| c.builds()), builds);
            env.stop(&mut cx);
        }

        /// ⌥1 ⌥2 ⌥3 still switch to Summary, Config and Snapshots, and
        /// Config and Snapshots are still wanted when first shown.
        #[test]
        fn m4_sections_unchanged() {
            let mut cx = TestAppContext::single();
            let env = env(&mut cx);
            let mut vcx = env.vcx(&cx);
            assert_eq!(
                Section::ALL[..3],
                [Section::Summary, Section::Config, Section::Snapshots]
            );
            assert!(env.data.read_with(&vcx, |d, _| d.wanted(DetailKind::Config)
                || d.loading(DetailKind::Config)
                || d.config.is_some()));
            vcx.simulate_keystrokes("alt-2");
            assert_eq!(env.section(&mut vcx), Section::Config);
            assert!(env.view.read_with(&vcx, |v, _| v.config().is_some()));
            vcx.simulate_keystrokes("alt-3");
            assert_eq!(env.section(&mut vcx), Section::Snapshots);
            wait(&mut vcx, "the snapshots", |_| env.count("/snapshot") == 1);
            vcx.simulate_keystrokes("alt-4");
            assert_eq!(env.section(&mut vcx), Section::Charts);
            vcx.simulate_keystrokes("alt-1");
            assert_eq!(env.section(&mut vcx), Section::Summary);
            vcx.simulate_keystrokes("alt-3");
            assert_eq!(env.section(&mut vcx), Section::Snapshots);
            assert!(
                env.view.read_with(&vcx, |v, _| v.snapshots().is_some()),
                "the Snapshots section kept"
            );
            env.stop(&mut cx);
        }
    }
}
