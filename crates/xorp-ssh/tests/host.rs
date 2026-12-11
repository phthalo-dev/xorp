use std::io::Write;
use xorp_ssh::resolve_host;

fn cfg(text: &str) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(text.as_bytes()).unwrap();
    f
}

#[test]
fn bare_host_defaults() {
    let s = resolve_host("pve1", None).unwrap();
    assert_eq!(
        (s.user.as_str(), s.port, s.hostname.as_str()),
        ("root", 22, "pve1")
    );
    assert_eq!(s.alias, "pve1");
}

#[test]
fn user_and_port_in_input() {
    let s = resolve_host("admin@10.0.0.5:2222", None).unwrap();
    assert_eq!(
        (s.user.as_str(), s.port, s.hostname.as_str()),
        ("admin", 2222, "10.0.0.5")
    );
}

#[test]
fn config_applied_with_tilde_expansion() {
    let f =
        cfg("Host pve1\n  HostName 10.0.0.5\n  User ops\n  Port 2200\n  IdentityFile ~/.ssh/pve\n");
    let s = resolve_host("pve1", Some(f.path())).unwrap();
    assert_eq!(s.alias, "pve1");
    assert_eq!(s.hostname, "10.0.0.5");
    assert_eq!(s.user, "ops");
    assert_eq!(s.port, 2200);
    let home = dirs::home_dir().unwrap();
    assert_eq!(s.identity_files.len(), 1);
    assert!(s.identity_files[0].starts_with(&home));
    assert!(s.identity_files[0].ends_with(".ssh/pve"));
}

#[test]
fn explicit_user_and_port_win_over_config() {
    let f = cfg("Host pve1\n  HostName 10.0.0.5\n  User ops\n  Port 2200\n");
    let s = resolve_host("admin@pve1:23", Some(f.path())).unwrap();
    assert_eq!(
        (s.user.as_str(), s.port, s.hostname.as_str()),
        ("admin", 23, "10.0.0.5")
    );
}

#[test]
fn host_absent_from_config_uses_defaults() {
    let f = cfg("Host other\n  User ops\n");
    let s = resolve_host("pve1", Some(f.path())).unwrap();
    assert_eq!((s.user.as_str(), s.port), ("root", 22));
}

#[test]
fn malformed_config_is_config_error() {
    let f = cfg("Host pve1\n  Port notanumber\n");
    let e = resolve_host("pve1", Some(f.path())).unwrap_err();
    assert!(matches!(e, xorp_ssh::SshError::Config(_)), "{e:?}");
}

#[test]
fn bad_port_input_is_error() {
    assert!(resolve_host("pve1:abc", None).is_err());
}
