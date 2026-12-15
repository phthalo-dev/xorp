//! A guest overview's Summary section: SSH to this guest with the user and
//! address it logs in with, then the guest's figures, its LAN and Tailscale
//! addresses after its status (each copies on click and has its own SSH),
//! every address one click further.
//!
//! The pure text helpers come first; [`GuestDetail::summary_body`] draws
//! the section.

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use gpui::{
    AnyElement, AppContext, ClipboardItem, Context, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    px,
};
use proxmox_api::{GuestInterface, GuestKind};

use super::view::{GuestDetail, GuestDetailEvent};
use crate::button::ButtonStyle;
use crate::guest_addr::{
    AddrFailure, AddrSource, AddrState, GuestAddr, Primary, config_addrs, primary, ranked,
};
use crate::sidebar::Tooltip;
use crate::theme::ActiveThemeExt;
use crate::tree_shell::START_GUEST_FIRST;

pub const NO_AGENT_TEXT: &str =
    "Install and enable the QEMU guest agent to see this VM's addresses.";
pub const STOPPED_TEXT: &str = "Start the guest to see its addresses.";
pub const NONE_FOUND_TEXT: &str = "No addresses found.";
pub const FROM_CONFIG: &str = " (from config)";
pub const SHOW_FEWER: &str = "Show fewer";
pub const SSH_BUTTON: &str = "SSH to this guest";
pub const SET_ADDRESS: &str = "Set SSH address…";
/// The Summary's button for a container's `pct enter` shell, named as the
/// menu item is.
pub const PCT_ENTER_BUTTON: &str = "Shell (pct enter)";
/// How long "Copied" shows by an address clicked.
const COPIED_FOR: Duration = Duration::from_millis(1500);

/// Why no address is listed, for the states that list none.
pub fn why_line(state: &AddrState) -> Option<&str> {
    match state {
        AddrState::NoAgent => Some(NO_AGENT_TEXT),
        AddrState::Stopped => Some(STOPPED_TEXT),
        AddrState::NoneFound => Some(NONE_FOUND_TEXT),
        AddrState::Forbidden(text) => Some(text),
        AddrState::Addrs(_) | AddrState::Loading => None,
    }
}

/// An address as listed: `ip (iface)`, and where it came from if that was
/// the config.
pub fn addr_text(addr: &GuestAddr) -> String {
    let from = match addr.source {
        AddrSource::Live => "",
        AddrSource::Config => FROM_CONFIG,
    };
    format!("{} ({}){from}", addr.ip, addr.iface)
}

/// The user control: `Log in as {user}…`.
pub fn login_as_text(user: &str) -> String {
    format!("Log in as {user}…")
}

/// The toggle that opens every address: `n` in all.
pub fn show_all_text(n: usize) -> String {
    format!("Show all addresses ({n})")
}

/// The Summary's address rows as drawn: the LAN and Tailscale rows, the
/// why-line when nothing is shown, every address when opened, and the
/// toggle between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddrRows {
    pub lan: Option<GuestAddr>,
    pub tailscale: Option<GuestAddr>,
    pub why: Option<String>,
    /// Every address (loopback, link-local and bridges too); empty unless
    /// opened.
    pub list: Vec<GuestAddr>,
    /// `Show all addresses (N)` or `Show fewer`, when the list holds more
    /// than the rows.
    pub toggle: Option<String>,
}

/// The address rows for `state` ([`crate::guest_detail::DetailData::addrs`]),
/// from the live answer and the config's addresses; `node` is the Proxmox
/// node's IPv4, to tell the LAN address; `show_all` opens the list.
pub fn addr_rows(
    state: &AddrState,
    live: Option<&Result<Vec<GuestInterface>, AddrFailure>>,
    config: &[GuestAddr],
    node: Option<Ipv4Addr>,
    show_all: bool,
) -> AddrRows {
    let shown = match state {
        AddrState::Addrs(addrs) => addrs.clone(),
        _ => Vec::new(),
    };
    let all = match (state, live) {
        (AddrState::Addrs(_) | AddrState::NoneFound, Some(Ok(ifaces))) => {
            ranked(ifaces, config, true)
        }
        _ => shown.clone(),
    };
    let Primary { lan, tailscale } = primary(&shown, node);
    let in_rows = usize::from(lan.is_some()) + usize::from(tailscale.is_some());
    let open = show_all && all.len() > in_rows;
    let toggle = (all.len() > in_rows).then(|| {
        if open {
            SHOW_FEWER.to_owned()
        } else {
            show_all_text(all.len())
        }
    });
    let why = why_line(state)
        .filter(|_| in_rows == 0 && !open)
        .map(str::to_owned);
    AddrRows {
        lan,
        tailscale,
        why,
        list: if open { all } else { Vec::new() },
        toggle,
    }
}

/// How long the guest has been up: `45s`, `12m`, `5h 2m`, `3d 4h`.
pub fn uptime_text(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{secs}s")
    }
}

/// A byte count in binary units: `512 MiB`, `1.5 GiB`.
fn bytes_text(bytes: u64) -> String {
    const MIB: f64 = (1u64 << 20) as f64;
    const GIB: f64 = (1u64 << 30) as f64;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else {
        format!("{:.0} MiB", b / MIB)
    }
}

/// Memory in use of the guest's total: `1.5 GiB / 4.0 GiB (38%)`.
pub fn memory_text(used: u64, total: u64) -> String {
    if total == 0 {
        return bytes_text(used);
    }
    let percent = (used as f64 / total as f64 * 100.).round();
    format!(
        "{} / {} ({percent:.0}%)",
        bytes_text(used),
        bytes_text(total)
    )
}

/// CPU use of the guest's cores: `12% of 2 cores`.
pub fn cpu_text(cpu: f64, cores: Option<u32>) -> String {
    let percent = format!("{:.0}%", (cpu * 100.).max(0.));
    match cores {
        Some(1) => format!("{percent} of 1 core"),
        Some(n) => format!("{percent} of {n} cores"),
        None => percent,
    }
}

/// `VMID {vmid} · VM|Container`.
pub fn kind_text(vmid: u32, kind: GuestKind) -> String {
    let kind = match kind {
        GuestKind::Qemu => "VM",
        GuestKind::Lxc => "Container",
    };
    format!("VMID {vmid} · {kind}")
}

/// A QEMU guest's agent, as the figures list it.
pub fn agent_text(enabled: bool) -> &'static str {
    if enabled { "Enabled" } else { "Not enabled" }
}

/// "Shell (pct enter)": `None` (not shown) for a VM; for a container,
/// why it is off, if it is.
pub fn pct_enter_button(kind: GuestKind, running: bool) -> Option<Option<&'static str>> {
    (kind == GuestKind::Lxc).then(|| ssh_disabled_reason(running))
}

/// Why SSH to the guest is off, as the button's tooltip: it isn't running.
pub fn ssh_disabled_reason(running: bool) -> Option<&'static str> {
    (!running).then_some(START_GUEST_FIRST)
}

impl GuestDetail {
    /// The Summary section.
    pub(super) fn summary_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let c = &theme.colors;
        let muted = c.text_muted;
        let data = self.data.read(cx);
        let config = data
            .config
            .as_ref()
            .map(|c| config_addrs(data.kind, &c.entries))
            .unwrap_or_default();
        let state = data.addrs();
        // The node's IPv4, to tell the guest's LAN address by.
        let node_ip = self
            .servers
            .read(cx)
            .ssh_address(&data.server, &data.node)
            .and_then(|a| a.parse::<Ipv4Addr>().ok());
        let rows = addr_rows(&state, data.live.as_ref(), &config, node_ip, self.show_all);
        let running = data.running();
        let (vmid, kind, node) = (data.vmid, data.kind, data.node.clone());
        let status = data.status.clone();
        let (user, address) = self
            .servers
            .read(cx)
            .state(&data.server)
            .map(|s| {
                let address = s.config.guests.get(&vmid).and_then(|g| g.address.clone());
                (s.config.guest_user(vmid).to_owned(), address)
            })
            .unwrap_or_else(|| ("root".to_owned(), None));
        let copied = self.copied.as_ref().map(|(ip, _)| *ip);

        let link = |id: &'static str, text: String| {
            div()
                .id(id)
                .text_color(c.text_accent)
                .cursor_pointer()
                .hover(|s| s.underline())
                .child(text)
        };

        // An address: click copies it; its SSH button logs in there.
        let addr_item = |id: &'static str, i: usize, addr: &GuestAddr, text: String| {
            let ip = addr.ip;
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .id((id, i))
                        .debug_selector(move || format!("{id}-{i}"))
                        .cursor_pointer()
                        .font_family("Menlo")
                        .hover(|s| s.text_color(c.text_accent))
                        .child(text)
                        .on_click(cx.listener(move |v, _, _, cx| v.copy_addr(ip, cx))),
                )
                .when(copied == Some(ip), |d| {
                    d.child(div().text_size(px(11.)).text_color(muted).child("Copied"))
                })
                .child(
                    div()
                        .id((SharedString::from(format!("{id}-ssh")), i))
                        .px(px(5.))
                        .rounded(px(3.))
                        .text_size(px(11.))
                        .border_1()
                        .border_color(c.border_variant)
                        .when(running, |d| {
                            d.cursor_pointer()
                                .hover(|s| s.bg(c.element_hover))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(GuestDetailEvent::Ssh(Some(ip)))
                                }))
                        })
                        .when(!running, |d| d.text_color(muted))
                        .child("SSH"),
                )
        };
        let mut addr_facts: Vec<(&'static str, AnyElement)> = Vec::new();
        if let Some(lan) = &rows.lan {
            let item = addr_item("summary-lan", 0, lan, lan.ip.to_string());
            addr_facts.push(("LAN", item.into_any_element()));
        }
        if let Some(ts) = &rows.tailscale {
            let item = addr_item("summary-tailscale", 0, ts, ts.ip.to_string());
            addr_facts.push(("Tailscale", item.into_any_element()));
        }
        if let Some(why) = &rows.why {
            addr_facts.push((
                "Addresses",
                div()
                    .debug_selector(|| "summary-addresses-why".to_owned())
                    .text_color(muted)
                    .child(why.clone())
                    .into_any_element(),
            ));
        } else if matches!(state, AddrState::Loading) {
            addr_facts.push((
                "Addresses",
                div().text_color(muted).child("…").into_any_element(),
            ));
        }
        if rows.toggle.is_some() || !rows.list.is_empty() {
            let mut more = div().flex().flex_col().gap(px(4.));
            for (i, addr) in rows.list.iter().enumerate() {
                more = more.child(addr_item("summary-addr", i, addr, addr_text(addr)));
            }
            if let Some(toggle) = rows.toggle.clone() {
                more = more.child(
                    link("summary-show-all", toggle)
                        .on_click(cx.listener(|v, _, _, cx| v.toggle_show_all(cx))),
                );
            }
            addr_facts.push(("", more.into_any_element()));
        }

        let disabled = ssh_disabled_reason(running);
        let ssh_button = crate::button::button(
            "summary-ssh",
            SSH_BUTTON,
            ButtonStyle::Filled,
            disabled.is_none(),
            c,
        )
        .font_weight(FontWeight::MEDIUM)
        .when(disabled.is_none(), |d| {
            d.on_click(cx.listener(|_, _, _, cx| cx.emit(GuestDetailEvent::Ssh(None))))
        })
        .when_some(disabled, |d, reason| {
            d.tooltip(move |_, cx| cx.new(|_| Tooltip(SharedString::from(reason))).into())
        });
        let pct_enter = pct_enter_button(kind, running).map(|disabled| {
            crate::button::button(
                "summary-pct-enter",
                PCT_ENTER_BUTTON,
                ButtonStyle::Filled,
                disabled.is_none(),
                c,
            )
            .when(disabled.is_none(), |d| {
                d.on_click(cx.listener(|_, _, _, cx| cx.emit(GuestDetailEvent::PctEnter)))
            })
            .when_some(disabled, |d, reason| {
                d.tooltip(move |_, cx| cx.new(|_| Tooltip(SharedString::from(reason))).into())
            })
        });
        let address_text = match &address {
            Some(address) => format!("{SET_ADDRESS} ({address})"),
            None => SET_ADDRESS.to_owned(),
        };
        let ssh_row = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(ssh_button)
            .children(pct_enter)
            .child(
                link("summary-login-as", login_as_text(&user))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(GuestDetailEvent::LoginAs))),
            )
            .child(
                link("summary-set-address", address_text)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(GuestDetailEvent::SetAddress))),
            );

        let mut facts: Vec<(&'static str, AnyElement)> = Vec::new();
        let text = |t: String| t.into_any_element();
        let status_word = status
            .as_ref()
            .map(|s| s.status.clone())
            .unwrap_or_else(|| if running { "running" } else { "stopped" }.to_owned());
        facts.push(("Status", text(status_word)));
        facts.extend(addr_facts);
        if let Some(s) = &status {
            if let Some(uptime) = s.uptime.filter(|_| running) {
                facts.push(("Uptime", text(uptime_text(uptime))));
            }
            if let Some(cpu) = s.cpu.filter(|_| running) {
                facts.push(("CPU", text(cpu_text(cpu, s.cpus))));
            }
            if let (Some(mem), Some(maxmem)) = (s.mem, s.maxmem) {
                facts.push(("Memory", text(memory_text(mem, maxmem))));
            }
        }
        if !node.is_empty() {
            facts.push(("Node", text(node)));
        }
        facts.push(("Guest", text(kind_text(vmid, kind))));
        if let (GuestKind::Qemu, Some(s)) = (kind, &status) {
            facts.push(("Guest agent", text(agent_text(s.agent).to_owned())));
        }
        let figures = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(facts.into_iter().map(|(name, value)| {
                div()
                    .flex()
                    .gap(px(12.))
                    .child(div().flex_none().w(px(110.)).text_color(muted).child(name))
                    .child(div().min_w_0().child(value))
            }));

        div()
            .id("summary")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(ssh_row)
            .child(figures)
            .into_any_element()
    }

    /// `Show all` / `Show fewer`.
    pub fn toggle_show_all(&mut self, cx: &mut Context<Self>) {
        self.show_all = !self.show_all;
        cx.notify();
    }

    /// Copies `ip` and says so by it for a moment.
    fn copy_addr(&mut self, ip: IpAddr, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(ip.to_string()));
        let clear = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |v, cx| {
                v.copied = None;
                cx.notify();
            });
        });
        self.copied = Some((ip, clear));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ifc(name: &str, addrs: &[&str]) -> GuestInterface {
        GuestInterface {
            name: name.into(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        }
    }

    fn cfg(ip: &str) -> GuestAddr {
        GuestAddr {
            ip: ip.parse().unwrap(),
            iface: "net0".into(),
            source: AddrSource::Config,
        }
    }

    /// Review Focus #1: each state's line is the copy table's, exactly.
    #[test]
    fn why_lines_exact() {
        assert_eq!(
            why_line(&AddrState::NoAgent),
            Some("Install and enable the QEMU guest agent to see this VM's addresses.")
        );
        assert_eq!(
            why_line(&AddrState::Stopped),
            Some("Start the guest to see its addresses.")
        );
        assert_eq!(why_line(&AddrState::NoneFound), Some("No addresses found."));
        // I2: a refusal shows Proxmox's text, not the agent line.
        let refused = "The API token can't do that on pve.test: Permission check failed \
                       (/vms/101, VM.GuestAgent.Audit)";
        assert_eq!(
            why_line(&AddrState::Forbidden(refused.into())),
            Some(refused)
        );
        assert_eq!(why_line(&AddrState::Loading), None);
        assert_eq!(why_line(&AddrState::Addrs(vec![cfg("10.0.0.5")])), None);

        // Through the rows: a why-line only when nothing is shown.
        for state in [
            AddrState::NoAgent,
            AddrState::Stopped,
            AddrState::NoneFound,
            AddrState::Forbidden(refused.into()),
        ] {
            let rows = addr_rows(&state, None, &[], None, false);
            assert_eq!(rows.why.as_deref(), why_line(&state));
            assert_eq!((rows.lan, rows.tailscale), (None, None));
            assert!(rows.list.is_empty());
            assert_eq!(rows.toggle, None);
        }

        // Only hidden addresses: none found, and Show all lists them.
        let live = Ok(vec![
            ifc("lo", &["127.0.0.1"]),
            ifc("docker0", &["172.17.0.1"]),
        ]);
        let hidden = addr_rows(&AddrState::NoneFound, Some(&live), &[], None, false);
        assert_eq!(hidden.why.as_deref(), Some("No addresses found."));
        assert_eq!(hidden.toggle.as_deref(), Some("Show all addresses (2)"));
        let all = addr_rows(&AddrState::NoneFound, Some(&live), &[], None, true);
        assert_eq!(all.why, None);
        assert_eq!(all.toggle.as_deref(), Some("Show fewer"));
        assert_eq!(all.list.len(), 2);

        // Texts.
        assert_eq!(addr_text(&cfg("10.0.0.5")), "10.0.0.5 (net0) (from config)");
        let live_addr = GuestAddr {
            ip: "100.101.2.3".parse().unwrap(),
            iface: "tailscale0".into(),
            source: AddrSource::Live,
        };
        assert_eq!(addr_text(&live_addr), "100.101.2.3 (tailscale0)");
        assert_eq!(login_as_text("root"), "Log in as root…");
        assert_eq!(SSH_BUTTON, "SSH to this guest");
        assert_eq!(SET_ADDRESS, "Set SSH address…");
        assert_eq!(ssh_disabled_reason(false), Some("Start the guest first."));
        assert_eq!(ssh_disabled_reason(true), None);
        assert_eq!(kind_text(101, GuestKind::Qemu), "VMID 101 · VM");
        assert_eq!(kind_text(200, GuestKind::Lxc), "VMID 200 · Container");
    }

    /// I1: "Shell (pct enter)" is offered for containers only, and only
    /// enabled while the container runs.
    #[test]
    fn pct_enter_button_for_running_containers() {
        assert_eq!(PCT_ENTER_BUTTON, "Shell (pct enter)");
        assert_eq!(pct_enter_button(GuestKind::Qemu, true), None);
        assert_eq!(pct_enter_button(GuestKind::Qemu, false), None);
        assert_eq!(pct_enter_button(GuestKind::Lxc, true), Some(None));
        assert_eq!(
            pct_enter_button(GuestKind::Lxc, false),
            Some(Some("Start the guest first."))
        );
    }

    /// The Docker host: LAN and Tailscale rows; Show all lists all six,
    /// bridges and loopback included.
    #[test]
    fn docker_host_rows_and_toggle() {
        let live = Ok(vec![
            ifc("lo", &["127.0.0.1"]),
            ifc("eth0", &["192.168.1.40", "fe80::1", "2001:db8::40"]),
            ifc("docker0", &["172.17.0.1"]),
            ifc("tailscale0", &["100.101.2.3"]),
        ]);
        let state = AddrState::Addrs(ranked(live.as_ref().unwrap(), &[], false));
        let rows = addr_rows(&state, Some(&live), &[], None, false);
        let ip = |a: &Option<GuestAddr>| a.as_ref().map(|a| a.ip.to_string());
        assert_eq!(ip(&rows.lan).as_deref(), Some("192.168.1.40"));
        assert_eq!(ip(&rows.tailscale).as_deref(), Some("100.101.2.3"));
        assert!(rows.list.is_empty());
        assert_eq!(rows.why, None);
        assert_eq!(rows.toggle.as_deref(), Some("Show all addresses (6)"));
        let all = addr_rows(&state, Some(&live), &[], None, true);
        assert_eq!(all.list.len(), 6);
        assert_eq!(all.toggle.as_deref(), Some(SHOW_FEWER));
        // Nothing beyond the row: no toggle.
        let plain = Ok(vec![ifc("eth0", &["192.168.1.40"])]);
        let state = AddrState::Addrs(ranked(plain.as_ref().unwrap(), &[], false));
        assert_eq!(
            addr_rows(&state, Some(&plain), &[], None, false).toggle,
            None
        );
        // Only IPv6: no rows, no why-line, but the list is offered.
        let v6 = Ok(vec![ifc("eth0", &["2001:db8::40"])]);
        let state = AddrState::Addrs(ranked(v6.as_ref().unwrap(), &[], false));
        let rows = addr_rows(&state, Some(&v6), &[], None, false);
        assert_eq!((rows.lan, rows.tailscale, rows.why), (None, None, None));
        assert_eq!(rows.toggle.as_deref(), Some("Show all addresses (1)"));
    }

    #[test]
    fn uptime_format() {
        assert_eq!(uptime_text(0), "0s");
        assert_eq!(uptime_text(45), "45s");
        assert_eq!(uptime_text(60), "1m");
        assert_eq!(uptime_text(12 * 60 + 59), "12m");
        assert_eq!(uptime_text(3600), "1h 0m");
        assert_eq!(uptime_text(5 * 3600 + 2 * 60 + 7), "5h 2m");
        assert_eq!(uptime_text(86_400), "1d 0h");
        assert_eq!(uptime_text(3 * 86_400 + 4 * 3600 + 59), "3d 4h");
    }

    #[test]
    fn memory_format() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        assert_eq!(memory_text(512 * MIB, 2 * GIB), "512 MiB / 2.0 GiB (25%)");
        assert_eq!(memory_text(3 * GIB / 2, 4 * GIB), "1.5 GiB / 4.0 GiB (38%)");
        assert_eq!(memory_text(0, GIB), "0 MiB / 1.0 GiB (0%)");
        assert_eq!(memory_text(GIB, 0), "1.0 GiB");
        assert_eq!(cpu_text(0.123, Some(2)), "12% of 2 cores");
        assert_eq!(cpu_text(0.03, Some(1)), "3% of 1 core");
        assert_eq!(cpu_text(0.5, None), "50%");
        assert_eq!(agent_text(true), "Enabled");
        assert_eq!(agent_text(false), "Not enabled");
    }
}
