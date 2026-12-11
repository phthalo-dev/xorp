use std::io::Write;
use std::path::PathBuf;

use russh::keys::{Algorithm, PrivateKey, PublicKey};
use xorp_ssh::{HostKeyStatus, HostSpec, check_host_key, fingerprint, trust_host_key};

fn key() -> PublicKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
        .unwrap()
        .public_key()
        .clone()
}

fn spec(host: &str, port: u16) -> HostSpec {
    HostSpec {
        alias: host.into(),
        hostname: host.into(),
        port,
        user: "root".into(),
        identity_files: Vec::<PathBuf>::new(),
    }
}

#[test]
fn empty_file_is_unknown_and_missing_file_too() {
    let f = tempfile::NamedTempFile::new().unwrap();
    let s = spec("pve1", 22);
    assert_eq!(
        check_host_key(f.path(), &s, &key()).unwrap(),
        HostKeyStatus::Unknown
    );
    let missing = f.path().with_extension("nope");
    assert_eq!(
        check_host_key(&missing, &s, &key()).unwrap(),
        HostKeyStatus::Unknown
    );
}

#[test]
fn trust_then_trusted() {
    let f = tempfile::NamedTempFile::new().unwrap();
    let (s, k) = (spec("pve1", 22), key());
    trust_host_key(f.path(), &s, &k).unwrap();
    assert_eq!(
        check_host_key(f.path(), &s, &k).unwrap(),
        HostKeyStatus::Trusted
    );
}

#[test]
fn different_key_is_changed_with_line() {
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(b"# comment\nother ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ\n").unwrap();
    let s = spec("pve1", 22);
    let old = key();
    trust_host_key(f.path(), &s, &old).unwrap();
    match check_host_key(f.path(), &s, &key()).unwrap() {
        HostKeyStatus::Changed {
            known_fingerprint,
            line,
        } => {
            assert_eq!(line, 3);
            assert_eq!(known_fingerprint, fingerprint(&old));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn nonstandard_port_uses_bracket_form() {
    let f = tempfile::NamedTempFile::new().unwrap();
    let (s, k) = (spec("pve1", 2222), key());
    trust_host_key(f.path(), &s, &k).unwrap();
    let text = std::fs::read_to_string(f.path()).unwrap();
    assert!(text.starts_with("[pve1]:2222 ssh-ed25519 "), "{text}");
    assert_eq!(
        check_host_key(f.path(), &s, &k).unwrap(),
        HostKeyStatus::Trusted
    );
    // same host on port 22 is a different entry
    assert_eq!(
        check_host_key(f.path(), &spec("pve1", 22), &k).unwrap(),
        HostKeyStatus::Unknown
    );
}

#[test]
fn hashed_entries_match() {
    // |1|salt|hash for "pve1" (salt = 20 bytes of 0x01), computed with HMAC-SHA1.
    use hmac::{Hmac, KeyInit, Mac};
    use sha1::Sha1;
    let salt = [1u8; 20];
    let mut mac = Hmac::<Sha1>::new_from_slice(&salt).unwrap();
    mac.update(b"[pve1]:2200");
    let hash = mac.finalize().into_bytes();
    let b64 = |b: &[u8]| data_encoding::BASE64.encode(b);
    let k = key();
    let line = format!(
        "|1|{}|{} {}\n",
        b64(&salt),
        b64(&hash),
        k.to_openssh().unwrap()
    );
    let mut f = tempfile::NamedTempFile::new().unwrap();
    f.write_all(line.as_bytes()).unwrap();
    assert_eq!(
        check_host_key(f.path(), &spec("pve1", 2200), &k).unwrap(),
        HostKeyStatus::Trusted
    );
    assert_eq!(
        check_host_key(f.path(), &spec("pve2", 2200), &k).unwrap(),
        HostKeyStatus::Unknown
    );
}

#[test]
fn fingerprint_is_openssh_format() {
    let fp = fingerprint(&key());
    assert!(fp.starts_with("SHA256:"));
    assert!(!fp.ends_with('='));
    assert_eq!(fp.len(), 7 + 43);
}
