//! Which addresses of a guest to show, in what order, and which to try for
//! SSH. Pure: no I/O.
#![allow(dead_code)] // consumed by later tasks

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use proxmox_api::{GuestInterface, GuestKind};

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

fn rank(ip: &IpAddr) -> u8 {
    match ip {
        IpAddr::V4(a) if is_tailscale(a) => 0,
        IpAddr::V4(a) if a.is_private() => 1,
        IpAddr::V4(_) => 2,
        IpAddr::V6(_) => 3,
    }
}

/// Live addresses ranked (Tailscale, RFC 1918, other v4, v6), then config
/// addresses not already seen live.
pub fn ranked(live: &[GuestInterface], config: &[GuestAddr], show_all: bool) -> Vec<GuestAddr> {
    let mut lives: Vec<GuestAddr> = Vec::new();
    for iface in live {
        if !show_all && hidden_iface(&iface.name) {
            continue;
        }
        for ip in &iface.addrs {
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
        if !out.iter().any(|a| a.ip == c.ip) {
            out.push(c.clone());
        }
    }
    out
}

/// `live`: `None` = not fetched yet; `Some(Err)` = the query failed.
/// While `live` is `None` the result is `Addrs(config)`, possibly empty
/// (the view shows a loading state); `NoneFound` only follows a
/// successful empty answer.
pub fn addr_state(
    kind: GuestKind,
    running: bool,
    agent_enabled: bool,
    live: Option<&Result<Vec<GuestInterface>, ()>>,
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
        None => AddrState::Addrs(config.to_vec()),
        Some(Err(())) => config_only().unwrap_or(match kind {
            GuestKind::Qemu => AddrState::NoAgent,
            GuestKind::Lxc => AddrState::NoneFound,
        }),
        Some(Ok(ifaces)) => {
            if ifaces.iter().all(|i| i.addrs.is_empty()) && config.is_empty() {
                AddrState::NoneFound
            } else {
                AddrState::Addrs(ranked(ifaces, config, false))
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

    #[test]
    fn states() {
        let cfg = config_addrs(GuestKind::Qemu, &kv("ipconfig0", "ip=10.0.0.9/24"));
        let q = GuestKind::Qemu;
        assert_eq!(addr_state(q, false, true, None, &[]), AddrState::Stopped);
        assert_eq!(
            addr_state(q, true, true, Some(&Err(())), &[]),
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
            addr_state(q, true, true, Some(&Err(())), &cfg),
            AddrState::Addrs(cfg.clone())
        );
        assert_eq!(
            addr_state(GuestKind::Lxc, true, false, Some(&Err(())), &[]),
            AddrState::NoneFound
        );
    }

    #[test]
    fn live_not_fetched_is_loading_not_none_found() {
        assert_eq!(
            addr_state(GuestKind::Qemu, true, true, None, &[]),
            AddrState::Addrs(vec![])
        );
        assert_eq!(
            addr_state(GuestKind::Lxc, true, false, None, &[]),
            AddrState::Addrs(vec![])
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
}
