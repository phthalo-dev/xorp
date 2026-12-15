//! Which addresses of a guest to show, in what order, and which to try for
//! SSH. Pure: no I/O.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use proxmox_api::{ApiError, GuestInterface, GuestKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrSource {
    Live,
    Config,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestAddr {
    pub ip: IpAddr,
    pub iface: String,
    pub source: AddrSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddrState {
    Addrs(Vec<GuestAddr>),
    NoAgent,
    Stopped,
    NoneFound,
    /// The address query was refused (403): Proxmox's text, as
    /// [`ApiError::message`] gives it.
    Forbidden(String),
    /// Live addresses not fetched yet and no config addresses to show.
    Loading,
}

/// Why a live address query failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddrFailure {
    /// No agent, the agent not answering, or any other error: shown as no
    /// agent (QEMU) or no addresses (LXC), never as an error.
    NoAgent,
    /// Refused (403): the token lacks a permission, which the text names.
    Forbidden(String),
}

impl AddrFailure {
    /// `e`, as the address line treats it.
    pub fn of(e: &ApiError) -> AddrFailure {
        match e {
            ApiError::Forbidden { .. } => AddrFailure::Forbidden(e.message()),
            _ => AddrFailure::NoAgent,
        }
    }
}

fn parse_cfg_ip(s: &str) -> Option<IpAddr> {
    s.split('/').next()?.parse().ok()
}

fn index_suffix(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Static addresses from a guest config. `dhcp`, `auto` and `manual` yield
/// nothing.
pub fn config_addrs(kind: GuestKind, entries: &[(String, String)]) -> Vec<GuestAddr> {
    let prefix = match kind {
        GuestKind::Qemu => "ipconfig",
        GuestKind::Lxc => "net",
    };
    let mut out = Vec::new();
    for (key, value) in entries {
        if !index_suffix(key, prefix) {
            continue;
        }
        let mut iface = key.clone();
        let mut ips = Vec::new();
        for part in value.split(',') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            match k.trim() {
                "name" if kind == GuestKind::Lxc && !v.is_empty() => iface = v.to_string(),
                "ip" | "ip6" => ips.extend(parse_cfg_ip(v.trim())),
                _ => {}
            }
        }
        out.extend(ips.into_iter().map(|ip| GuestAddr {
            ip,
            iface: iface.clone(),
            source: AddrSource::Config,
        }));
    }
    out
}

fn is_link_local_v6(a: &Ipv6Addr) -> bool {
    a.segments()[0] & 0xffc0 == 0xfe80
}

fn is_tailscale(a: &Ipv4Addr) -> bool {
    let o = a.octets();
    o[0] == 100 && (64..128).contains(&o[1])
}

fn hidden_iface(name: &str) -> bool {
    name == "lo"
        || ["docker", "br-", "veth", "virbr", "cni", "flannel"]
            .iter()
            .any(|p| name.starts_with(p))
}

fn hidden_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || is_link_local_v6(a),
    }
}

/// `::ffff:a.b.c.d` becomes the plain v4 address.
fn canon(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(a) => a.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

fn rank(ip: &IpAddr) -> u8 {
    match ip {
        IpAddr::V4(a) if is_tailscale(a) => 0,
        IpAddr::V4(a) if a.is_private() => 1,
        IpAddr::V4(_) => 2,
        IpAddr::V6(_) => 3,
    }
}

/// The two addresses the Summary leads with.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Primary {
    /// The main private IPv4 on the local network.
    pub lan: Option<GuestAddr>,
    pub tailscale: Option<GuestAddr>,
}

/// Interfaces whose addresses aren't the guest's LAN address: loopback,
/// container and VM bridges, VPN tunnels, Home Assistant's own network.
fn internal_iface(name: &str) -> bool {
    name == "lo"
        || name == "hassio"
        || [
            "docker",
            "br-",
            "veth",
            "virbr",
            "cni",
            "flannel",
            "tailscale",
            "wg",
            "tun",
            "zt",
        ]
        .iter()
        .any(|p| name.starts_with(p))
}

/// The LAN and Tailscale addresses among `addrs` (in their order). The LAN
/// address is a private IPv4 on an interface that isn't internal,
/// preferring one in the same /24 as the node's address `node`: the agent
/// gives no netmask, and home networks are almost always /24.
pub fn primary(addrs: &[GuestAddr], node: Option<Ipv4Addr>) -> Primary {
    let v4 = |a: &GuestAddr| match a.ip {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    };
    let tailscale = addrs
        .iter()
        .find(|a| v4(a).is_some_and(|ip| is_tailscale(&ip)))
        .cloned();
    let lans: Vec<&GuestAddr> = addrs
        .iter()
        .filter(|a| !internal_iface(&a.iface))
        .filter(|a| v4(a).is_some_and(|ip| ip.is_private() && !is_tailscale(&ip)))
        .collect();
    let same_net = |a: &&&GuestAddr| {
        node.zip(v4(a))
            .is_some_and(|(n, ip)| n.octets()[..3] == ip.octets()[..3])
    };
    let lan = lans
        .iter()
        .find(same_net)
        .or(lans.first())
        .map(|a| (*a).clone());
    Primary { lan, tailscale }
}

/// Live addresses ranked (Tailscale, RFC 1918, other v4, v6), then config
/// addresses not already seen live.
pub fn ranked(live: &[GuestInterface], config: &[GuestAddr], show_all: bool) -> Vec<GuestAddr> {
    let mut lives: Vec<GuestAddr> = Vec::new();
    for iface in live {
        if !show_all && hidden_iface(&iface.name) {
            continue;
        }
        for ip in iface.addrs.iter().copied().map(canon) {
            let ip = &ip;
            if (!show_all && hidden_ip(ip)) || lives.iter().any(|a| a.ip == *ip) {
                continue;
            }
            lives.push(GuestAddr {
                ip: *ip,
                iface: iface.name.clone(),
                source: AddrSource::Live,
            });
        }
    }
    lives.sort_by_key(|a| rank(&a.ip)); // stable: iface then address order
    let mut out = lives;
    for c in config {
        let ip = canon(c.ip);
        if !out.iter().any(|a| a.ip == ip) {
            out.push(GuestAddr { ip, ..c.clone() });
        }
    }
    out
}

/// `live`: `None` = not fetched yet; `Some(Err)` = the query failed (a
/// refusal is [`AddrState::Forbidden`] when no config address is shown).
/// While `live` is `None` the result is `Addrs(config)`, or `Loading` with
/// no config. After a successful answer, `NoneFound` means nothing is
/// shown by default (no live address survives the default filter and
/// there is no config); the view can still offer "Show all" when
/// `ranked(.., true)` is non-empty.
pub fn addr_state(
    kind: GuestKind,
    running: bool,
    agent_enabled: bool,
    live: Option<&Result<Vec<GuestInterface>, AddrFailure>>,
    config: &[GuestAddr],
) -> AddrState {
    let config_only = || {
        if config.is_empty() {
            None
        } else {
            Some(AddrState::Addrs(config.to_vec()))
        }
    };
    if !running {
        return config_only().unwrap_or(AddrState::Stopped);
    }
    if kind == GuestKind::Qemu && !agent_enabled {
        return config_only().unwrap_or(AddrState::NoAgent);
    }
    match live {
        None => config_only().unwrap_or(AddrState::Loading),
        Some(Err(AddrFailure::Forbidden(text))) => {
            config_only().unwrap_or_else(|| AddrState::Forbidden(text.clone()))
        }
        Some(Err(AddrFailure::NoAgent)) => config_only().unwrap_or(match kind {
            GuestKind::Qemu => AddrState::NoAgent,
            GuestKind::Lxc => AddrState::NoneFound,
        }),
        Some(Ok(ifaces)) => {
            let shown = ranked(ifaces, config, false);
            if shown.is_empty() {
                AddrState::NoneFound
            } else {
                AddrState::Addrs(shown)
            }
        }
    }
}

/// Hosts to try, in order. IPv6 is not bracketed; callers add the port.
pub fn ssh_candidates(
    override_: Option<&str>,
    clicked: Option<IpAddr>,
    ranked: &[GuestAddr],
) -> Vec<String> {
    if let Some(o) = override_ {
        return vec![o.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    for ip in clicked.into_iter().chain(ranked.iter().map(|a| a.ip)) {
        let s = ip.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// True only for network-reachability failures, where trying the next
/// address makes sense.
pub fn falls_through(e: &xorp_ssh::SshError) -> bool {
    use std::io::ErrorKind as K;
    use xorp_ssh::SshError;
    match e {
        // `connect_with` reports its timeout this way.
        SshError::Protocol(m) => m == "connection timed out",
        SshError::Io(io) => match io.kind() {
            K::ConnectionRefused | K::TimedOut | K::AddrNotAvailable => true,
            K::HostUnreachable | K::NetworkUnreachable => true,
            // DNS failures surface as an uncategorized error from getaddrinfo.
            _ => {
                let m = io.to_string().to_lowercase();
                m.contains("lookup address")
                    || m.contains("name or service not known")
                    || m.contains("nodename nor servname")
                    || m.contains("temporary failure in name resolution")
            }
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    fn ifc(name: &str, addrs: &[&str]) -> GuestInterface {
        GuestInterface {
            name: name.into(),
            addrs: addrs.iter().map(|a| a.parse().unwrap()).collect(),
        }
    }
    fn ips(v: &[GuestAddr]) -> Vec<String> {
        v.iter().map(|a| a.ip.to_string()).collect()
    }
    fn kv(k: &str, v: &str) -> Vec<(String, String)> {
        vec![(k.into(), v.into())]
    }
    fn ip_of(a: &Option<GuestAddr>) -> Option<String> {
        a.as_ref().map(|a| a.ip.to_string())
    }

    fn shown(live: &[GuestInterface]) -> Vec<GuestAddr> {
        ranked(live, &[], false)
    }

    /// The user's Home Assistant VM: one LAN address among Home
    /// Assistant's own network and a Thread radio's IPv6.
    #[test]
    fn primary_home_assistant() {
        let live = vec![
            ifc(
                "enp0s18",
                &["192.168.1.139", "fd4e:d2d2:4aa9:46c3:d4ac:1dad:fe10:2e66"],
            ),
            ifc("hassio", &["172.30.32.1", "fd0c:ac1e:2100::1"]),
            ifc("wpan0", &["fdc4:4d20:7bd7:9167:0:ff:fe00:fc11"]),
        ];
        let p = primary(&shown(&live), Some(Ipv4Addr::new(192, 168, 1, 10)));
        assert_eq!(ip_of(&p.lan).as_deref(), Some("192.168.1.139"));
        assert_eq!(p.lan.unwrap().iface, "enp0s18");
        assert_eq!(p.tailscale, None);
    }

    /// The node's network wins; without it, interface order.
    #[test]
    fn primary_prefers_the_node_network() {
        let live = vec![ifc("eth0", &["10.0.0.5"]), ifc("eth1", &["192.168.1.40"])];
        let p = primary(&shown(&live), Some(Ipv4Addr::new(192, 168, 1, 10)));
        assert_eq!(ip_of(&p.lan).as_deref(), Some("192.168.1.40"));
        let p = primary(&shown(&live), None);
        assert_eq!(ip_of(&p.lan).as_deref(), Some("10.0.0.5"));
    }

    #[test]
    fn primary_skips_internal_interfaces() {
        let live = vec![
            ifc("hassio", &["172.30.32.1"]),
            ifc("docker0", &["172.17.0.1"]),
        ];
        let p = primary(&ranked(&live, &[], true), None);
        assert_eq!(p, Primary::default());
    }

    #[test]
    fn primary_tailscale_and_lan() {
        let live = vec![
            ifc("tailscale0", &["100.101.2.3"]),
            ifc("eth0", &["192.168.1.40"]),
        ];
        let p = primary(&shown(&live), None);
        assert_eq!(ip_of(&p.tailscale).as_deref(), Some("100.101.2.3"));
        assert_eq!(ip_of(&p.lan).as_deref(), Some("192.168.1.40"));
    }

    /// A stopped guest's static address is its LAN address.
    #[test]
    fn primary_from_config() {
        let config = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=192.168.1.50/24"));
        let p = primary(&config, None);
        assert_eq!(ip_of(&p.lan).as_deref(), Some("192.168.1.50"));
    }

    fn docker_host() -> Vec<GuestInterface> {
        vec![
            ifc("lo", &["127.0.0.1"]),
            ifc("eth0", &["192.168.1.40", "fe80::1", "2001:db8::40"]),
            ifc("docker0", &["172.17.0.1"]),
            ifc("tailscale0", &["100.101.2.3"]),
        ]
    }

    #[test]
    fn docker_host_prefers_tailscale() {
        let r = ranked(&docker_host(), &[], false);
        assert_eq!(ips(&r), ["100.101.2.3", "192.168.1.40", "2001:db8::40"]);
        let all = ranked(&docker_host(), &[], true);
        assert_eq!(
            ips(&all),
            [
                "100.101.2.3",
                "192.168.1.40",
                "172.17.0.1",
                "127.0.0.1",
                "fe80::1",
                "2001:db8::40"
            ]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
        );
    }

    #[test]
    fn show_all_includes_hidden() {
        let all = ips(&ranked(&docker_host(), &[], true));
        for h in ["172.17.0.1", "fe80::1", "127.0.0.1"] {
            assert!(all.contains(&h.to_string()), "{h}");
        }
    }

    #[test]
    fn config_after_live_and_deduped() {
        let cfg = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=10.0.0.9/24"));
        let live = vec![ifc("eth0", &["10.0.0.9"])];
        let r = ranked(&live, &cfg, false);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].source, AddrSource::Live);
        let r = ranked(&[ifc("eth0", &["8.8.8.8"])], &cfg, false);
        assert_eq!(ips(&r), ["8.8.8.8", "10.0.0.9"]);
        assert_eq!(r[1].source, AddrSource::Config);
    }

    #[test]
    fn config_fallback_qemu() {
        let e = vec![
            ("ipconfig0".into(), "ip=10.0.0.9/24,gw=10.0.0.1".into()),
            ("ipconfig1".into(), "ip=dhcp".into()),
            ("ipconfig2".into(), "ip=manual,ip6=auto".into()),
        ];
        let a = config_addrs(GuestKind::Qemu, &e);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].ip.to_string(), "10.0.0.9");
        assert_eq!(a[0].iface, "ipconfig0");
        assert_eq!(a[0].source, AddrSource::Config);
    }

    #[test]
    fn config_fallback_lxc() {
        let e = kv("net0", "name=eth0,bridge=vmbr0,ip=192.168.1.50/24,ip6=auto");
        let a = config_addrs(GuestKind::Lxc, &e);
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].ip.to_string(), "192.168.1.50");
        assert_eq!(a[0].iface, "eth0");
        // other keys are ignored
        assert!(config_addrs(GuestKind::Lxc, &kv("netfoo", "ip=1.2.3.4")).is_empty());
    }

    /// I2: a refused (403) address query is its own state, with Proxmox's
    /// text; any other failure is still no agent (QEMU) or none found
    /// (LXC). Config addresses are still listed first.
    #[test]
    fn forbidden_is_its_own_state() {
        let forbidden = ApiError::Forbidden {
            host: "pve.test".into(),
            reason: "Permission check failed (/vms/101, VM.GuestAgent.Audit)".into(),
        };
        let text = forbidden.message();
        assert!(text.contains("VM.GuestAgent.Audit"), "{text}");
        assert_eq!(
            AddrFailure::of(&forbidden),
            AddrFailure::Forbidden(text.clone())
        );
        for quiet in [
            ApiError::Timeout { host: "h".into() },
            ApiError::Http {
                host: "h".into(),
                status: 500,
                reason: "QEMU guest agent is not running".into(),
            },
        ] {
            assert_eq!(AddrFailure::of(&quiet), AddrFailure::NoAgent);
        }
        let refused = Err(AddrFailure::Forbidden(text.clone()));
        for kind in [GuestKind::Qemu, GuestKind::Lxc] {
            assert_eq!(
                addr_state(kind, true, true, Some(&refused), &[]),
                AddrState::Forbidden(text.clone()),
                "{kind:?}"
            );
        }
        let cfg = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=10.0.0.9/24"));
        assert_eq!(
            addr_state(GuestKind::Qemu, true, true, Some(&refused), &cfg),
            AddrState::Addrs(cfg)
        );
    }

    #[test]
    fn states() {
        let cfg = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=10.0.0.9/24"));
        let q = GuestKind::Qemu;
        assert_eq!(addr_state(q, false, true, None, &[]), AddrState::Stopped);
        assert_eq!(
            addr_state(q, true, true, Some(&Err(AddrFailure::NoAgent)), &[]),
            AddrState::NoAgent
        );
        assert_eq!(addr_state(q, true, false, None, &[]), AddrState::NoAgent);
        assert_eq!(
            addr_state(q, true, true, Some(&Ok(vec![])), &[]),
            AddrState::NoneFound
        );
        assert_eq!(
            addr_state(q, false, true, None, &cfg),
            AddrState::Addrs(cfg.clone())
        );
        assert_eq!(
            addr_state(q, true, true, Some(&Err(AddrFailure::NoAgent)), &cfg),
            AddrState::Addrs(cfg.clone())
        );
        assert_eq!(
            addr_state(
                GuestKind::Lxc,
                true,
                false,
                Some(&Err(AddrFailure::NoAgent)),
                &[]
            ),
            AddrState::NoneFound
        );
    }

    #[test]
    fn live_not_fetched_is_loading_not_none_found() {
        assert_eq!(
            addr_state(GuestKind::Qemu, true, true, None, &[]),
            AddrState::Loading
        );
        assert_eq!(
            addr_state(GuestKind::Lxc, true, false, None, &[]),
            AddrState::Loading
        );
        let cfg = config_addrs(GuestKind::Lxc, &kv("net0", "name=eth0,ip=10.0.0.5/24"));
        assert_eq!(
            addr_state(GuestKind::Lxc, true, false, None, &cfg),
            AddrState::Addrs(cfg)
        );
    }

    #[test]
    fn live_addrs_state() {
        let st = addr_state(GuestKind::Qemu, true, true, Some(&Ok(docker_host())), &[]);
        let AddrState::Addrs(a) = st else { panic!() };
        assert_eq!(ips(&a), ["100.101.2.3", "192.168.1.40", "2001:db8::40"]);
    }

    #[test]
    fn candidates() {
        let r = ranked(&docker_host(), &[], false);
        assert_eq!(
            ssh_candidates(Some("box.lan:2222"), Some("1.2.3.4".parse().unwrap()), &r),
            ["box.lan:2222"]
        );
        assert_eq!(
            ssh_candidates(None, Some("192.168.1.40".parse().unwrap()), &r),
            ["192.168.1.40", "100.101.2.3", "2001:db8::40"]
        );
        assert_eq!(
            ssh_candidates(None, Some("9.9.9.9".parse().unwrap()), &r),
            ["9.9.9.9", "100.101.2.3", "192.168.1.40", "2001:db8::40"]
        );
        assert_eq!(
            ssh_candidates(None, None, &r),
            ["100.101.2.3", "192.168.1.40", "2001:db8::40"]
        );
    }

    fn io_err(kind: io::ErrorKind) -> xorp_ssh::SshError {
        xorp_ssh::SshError::Io(io::Error::from(kind))
    }

    #[test]
    fn fallthrough_rules() {
        use io::ErrorKind as K;
        use xorp_ssh::SshError;
        for k in [
            K::ConnectionRefused,
            K::TimedOut,
            K::HostUnreachable,
            K::NetworkUnreachable,
            K::AddrNotAvailable,
        ] {
            assert!(falls_through(&io_err(k)), "{k:?}");
        }
        assert!(falls_through(&SshError::Protocol(
            "connection timed out".into()
        )));
        assert!(falls_through(&SshError::Io(io::Error::other(
            "failed to lookup address information: Name or service not known"
        ))));
        assert!(!falls_through(&io_err(K::PermissionDenied)));
        assert!(!falls_through(&io_err(K::ConnectionReset)));
        assert!(!falls_through(&io_err(K::UnexpectedEof)));
        assert!(!falls_through(&SshError::Protocol("bad packet".into())));
        assert!(!falls_through(&SshError::Config("x".into())));
        assert!(!falls_through(&SshError::AuthFailed {
            user: "root".into(),
            port: 22,
            tried: vec![],
            server_methods: vec![],
        }));
        assert!(!falls_through(&SshError::HostKeyNotReplaceable { line: 1 }));
        assert!(!falls_through(&SshError::HostKeyRevoked {
            fingerprint: "x".into(),
            line: 1
        }));
    }

    #[test]
    fn all_hidden_live_is_none_found_not_loading() {
        let live = vec![ifc("lo", &["127.0.0.1"]), ifc("docker0", &["172.17.0.1"])];
        for kind in [GuestKind::Qemu, GuestKind::Lxc] {
            assert_eq!(
                addr_state(kind, true, true, Some(&Ok(live.clone())), &[]),
                AddrState::NoneFound
            );
        }
        // hidden addresses remain reachable through show_all
        assert_eq!(ranked(&live, &[], true).len(), 2);
        // with config, the config shows
        let cfg = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=10.0.0.9/24"));
        assert_eq!(
            addr_state(GuestKind::Qemu, true, true, Some(&Ok(live)), &cfg),
            AddrState::Addrs(cfg)
        );
    }

    #[test]
    fn ipv4_mapped_v6_is_normalised() {
        let live = vec![ifc(
            "eth0",
            &[
                "::ffff:100.101.2.3",
                "::ffff:127.0.0.1",
                "::ffff:10.0.0.9",
                "10.0.0.9",
            ],
        )];
        let r = ranked(&live, &[], false);
        assert_eq!(ips(&r), ["100.101.2.3", "10.0.0.9"]);
        let cfg = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=10.0.0.9/24"));
        let mapped = vec![ifc("eth0", &["::ffff:10.0.0.9"])];
        let r = ranked(&mapped, &cfg, false);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].source, AddrSource::Live);
        assert_eq!(r[0].ip.to_string(), "10.0.0.9");
    }

    #[test]
    fn rank_boundaries() {
        let table = [
            ("100.63.255.255", 2),
            ("100.64.0.0", 0),
            ("100.127.255.255", 0),
            ("100.128.0.0", 2),
            ("172.15.255.255", 2),
            ("172.16.0.0", 1),
            ("172.31.255.255", 1),
            ("172.32.0.0", 2),
            ("192.168.0.1", 1),
            ("8.8.8.8", 2),
            ("2001:db8::1", 3),
        ];
        for (a, want) in table {
            assert_eq!(rank(&a.parse().unwrap()), want, "{a}");
        }
    }

    #[test]
    fn host_key_errors_never_fall_through() {
        use xorp_ssh::SshError;
        let key = russh::keys::parse_public_key_base64(
            "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
        )
        .unwrap();
        assert!(!falls_through(&SshError::UnknownHostKey {
            fingerprint: "SHA256:x".into(),
            key: Box::new(key.clone()),
        }));
        assert!(!falls_through(&SshError::HostKeyChanged {
            known_fingerprint: "a".into(),
            presented_fingerprint: "b".into(),
            line: 1,
            key: Box::new(key),
            key_type: "ssh-ed25519".into(),
        }));
    }
}
