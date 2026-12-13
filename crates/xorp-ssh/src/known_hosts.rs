//! Host key verification against an OpenSSH `known_hosts` file.
//!
//! russh's own `known_hosts` helpers miscount line numbers (comment lines are
//! skipped without advancing the counter) and write a stray blank line into an
//! empty file, so reading and appending are done here. Supports plain names,
//! `[host]:port`, comma lists, `*`/`?` globs with `!` negation, and hashed
//! `|1|salt|hash` entries (HMAC-SHA1, as OpenSSH writes them).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use data_encoding::BASE64;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{HashAlg, PublicKey, parse_public_key_base64};
use sha1::Sha1;

use crate::error::SshError;
use crate::host::HostSpec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Trusted,
    Unknown,
    Changed {
        known_fingerprint: String,
        line: usize,
    },
    /// The key is listed on an `@revoked` line that applies to this host.
    Revoked {
        line: usize,
    },
}

/// OpenSSH-style fingerprint: `SHA256:` + unpadded base64.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// The name OpenSSH matches on: bare host for port 22, else `[host]:port`.
/// Lowercased, as OpenSSH does before matching, hashing and writing, so a
/// hashed `|1|` entry (always hashed from the lowercase name) still matches.
fn host_token(spec: &HostSpec) -> String {
    let host = spec.hostname.to_ascii_lowercase();
    if spec.port == 22 {
        host
    } else {
        format!("[{host}]:{}", spec.port)
    }
}

fn glob(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

fn hashed_match(entry: &str, host: &str) -> bool {
    let mut parts = entry.split('|').skip(2);
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (
        BASE64.decode(salt.as_bytes()),
        BASE64.decode(hash.as_bytes()),
    ) else {
        return false;
    };
    Hmac::<Sha1>::new_from_slice(&salt)
        .map(|m| m.chain_update(host).verify_slice(&hash).is_ok())
        .unwrap_or(false)
}

fn host_field_matches(field: &str, host: &str) -> bool {
    let mut matched = false;
    for entry in field.split(',') {
        if let Some(neg) = entry.strip_prefix('!') {
            if glob(neg, host) {
                return false;
            }
        } else if entry.starts_with("|1|") {
            matched |= hashed_match(entry, host);
        } else {
            matched |= glob(entry, host);
        }
    }
    matched
}

type Entries = Vec<(usize, PublicKey)>;

/// A parsed known_hosts entry line: `revoked` is true for `@revoked`.
struct Parsed<'a> {
    revoked: bool,
    hosts: &'a str,
    key: PublicKey,
}

/// Parse one line (without its line ending). `None` for blank, comment,
/// `@cert-authority` (not a plain host key) and malformed lines.
fn parse_line(raw: &str) -> Option<Parsed<'_>> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut f = line.split_whitespace().peekable();
    let revoked = match f.peek() {
        Some(&"@revoked") => {
            f.next();
            true
        }
        Some(m) if m.starts_with('@') => return None,
        _ => false,
    };
    let (Some(hosts), Some(_algo), Some(b64)) = (f.next(), f.next(), f.next()) else {
        return None;
    };
    let key = parse_public_key_base64(b64).ok()?;
    Some(Parsed {
        revoked,
        hosts,
        key,
    })
}

/// The file's text, or empty if it does not exist.
fn read_known_hosts(path: &Path) -> Result<String, SshError> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}

/// `(normal, revoked)` `(1-based line, key)` entries that apply to `host`.
fn matching_keys(text: &str, host: &str) -> (Entries, Entries) {
    let mut out = vec![];
    let mut revoked = vec![];
    for (i, raw) in text.lines().enumerate() {
        let Some(p) = parse_line(raw) else { continue };
        if host_field_matches(p.hosts, host) {
            if p.revoked {
                revoked.push((i + 1, p.key));
            } else {
                out.push((i + 1, p.key));
            }
        }
    }
    (out, revoked)
}

pub fn check_host_key(
    known_hosts: &Path,
    spec: &HostSpec,
    key: &PublicKey,
) -> Result<HostKeyStatus, SshError> {
    Ok(status_in(&read_known_hosts(known_hosts)?, spec, key))
}

fn status_in(text: &str, spec: &HostSpec, key: &PublicKey) -> HostKeyStatus {
    let (entries, revoked) = matching_keys(text, &host_token(spec));
    // Revoked wins over everything, wherever it appears in the file.
    if let Some((line, _)) = revoked.iter().find(|(_, k)| k == key) {
        return HostKeyStatus::Revoked { line: *line };
    }
    if entries.iter().any(|(_, k)| k == key) {
        return HostKeyStatus::Trusted;
    }
    // Same algorithm, different key: changed. A different algorithm is just unknown.
    if let Some((line, known)) = entries
        .iter()
        .find(|(_, k)| k.algorithm() == key.algorithm())
    {
        return HostKeyStatus::Changed {
            known_fingerprint: fingerprint(known),
            line: *line,
        };
    }
    HostKeyStatus::Unknown
}

/// `SshError::HostKeyChanged` for `key`, the presented key.
pub(crate) fn host_key_changed(
    known_fingerprint: String,
    line: usize,
    key: &PublicKey,
) -> SshError {
    SshError::HostKeyChanged {
        known_fingerprint,
        presented_fingerprint: fingerprint(key),
        line,
        key: Box::new(key.clone()),
        key_type: key.algorithm().as_str().to_owned(),
    }
}

/// Serializes every known_hosts write in this process.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Held across read, check and write, so two writers never interleave. The
/// mutex covers this process; an advisory `flock` on the file's directory
/// covers other xorp processes. The directory, not the file, is locked
/// because `replace_host_key` renames a new file over the old one, and a
/// lock on the old file would not stop a writer that opened the new one.
/// Fields drop in order: the flock is released before the mutex.
struct WriteGuard {
    _dir: Option<File>,
    _process: MutexGuard<'static, ()>,
}

/// `path` with symlinks resolved when it exists, so the lock and the temp
/// file are in the directory the data really lives in.
fn real_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn lock_for_write(path: &Path) -> Result<WriteGuard, SshError> {
    // A panic elsewhere while holding it leaves nothing half-done in memory.
    let process = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = match path.parent() {
        Some(d) if d.as_os_str().is_empty() => Path::new("."),
        Some(d) => d,
        None => Path::new("."),
    };
    let dir = match File::open(dir) {
        Ok(d) => match d.lock() {
            Ok(()) => Some(d),
            // A filesystem without flock: the in-process lock still holds.
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => None,
            Err(e) => return Err(e.into()),
        },
        // No directory, so no file: nothing will be written.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    Ok(WriteGuard {
        _dir: dir,
        _process: process,
    })
}

/// Append the key to known_hosts. Never rewrites existing lines.
pub fn trust_host_key(
    known_hosts: &Path,
    spec: &HostSpec,
    key: &PublicKey,
) -> Result<(), SshError> {
    if let Some(parent) = known_hosts.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let target = real_path(known_hosts);
    let _guard = lock_for_write(&target)?;
    // Never offer a one-click accept of a changed or revoked key.
    match check_host_key(&target, spec, key)? {
        HostKeyStatus::Revoked { line } => {
            return Err(SshError::HostKeyRevoked {
                fingerprint: fingerprint(key),
                line,
            });
        }
        HostKeyStatus::Changed {
            known_fingerprint,
            line,
        } => return Err(host_key_changed(known_fingerprint, line, key)),
        HostKeyStatus::Trusted => return Ok(()),
        HostKeyStatus::Unknown => {}
    }
    let existing = std::fs::read(&target).unwrap_or_default();
    let mut line = String::new();
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        line.push('\n');
    }
    let openssh = key
        .to_openssh()
        .map_err(|e| SshError::Protocol(e.to_string()))?;
    line.push_str(&format!("{} {}\n", host_token(spec), openssh));
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&target)?
        .write_all(line.as_bytes())?;
    Ok(())
}

/// Replace a changed host key: drop this host's entries for the old key
/// (whose fingerprint the user was shown as `expected_old`) and append
/// `host_token key`. Every other byte of the file is kept.
///
/// Refuses, writing nothing, when:
/// - the key is `@revoked` for this host (`HostKeyRevoked`);
/// - the file no longer shows `expected_old` as this host's key
///   (`HostKeyChanged` with the current values, or `UnknownHostKey` if no
///   key of this type is listed any more): the user approved a different
///   change from the one the file now needs;
/// - a line holding the old key for this host uses a wildcard or `!` pattern
///   (`HostKeyNotReplaceable`): those cover other hosts too.
///
/// A line whose host field is only this host (or a hashed entry for it) is
/// removed; in a comma list only this host's names are taken out. The new
/// file is written beside the old one, fsynced, then renamed over it, with
/// the old file's permissions. A symlinked known_hosts is written through.
pub fn replace_host_key(
    known_hosts: &Path,
    spec: &HostSpec,
    expected_old: &str,
    key: &PublicKey,
) -> Result<(), SshError> {
    let target = real_path(known_hosts);
    let _guard = lock_for_write(&target)?;
    let text = read_known_hosts(&target)?;
    match status_in(&text, spec, key) {
        HostKeyStatus::Trusted => return Ok(()),
        HostKeyStatus::Revoked { line } => {
            return Err(SshError::HostKeyRevoked {
                fingerprint: fingerprint(key),
                line,
            });
        }
        HostKeyStatus::Unknown => {
            return Err(SshError::UnknownHostKey {
                fingerprint: fingerprint(key),
                key: Box::new(key.clone()),
            });
        }
        HostKeyStatus::Changed {
            known_fingerprint,
            line,
        } if known_fingerprint != expected_old => {
            return Err(host_key_changed(known_fingerprint, line, key));
        }
        HostKeyStatus::Changed { .. } => {}
    }

    let token = host_token(spec);
    let crlf = text
        .split_inclusive('\n')
        .next()
        .is_some_and(|l| l.ends_with("\r\n"));
    let eol = if crlf { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len() + 128);
    let mut edited = false;
    for (i, seg) in text.split_inclusive('\n').enumerate() {
        let body = seg.trim_end_matches('\n').trim_end_matches('\r');
        let old = parse_line(body).filter(|p| {
            !p.revoked && host_field_matches(p.hosts, &token) && fingerprint(&p.key) == expected_old
        });
        let Some(p) = old else {
            out.push_str(seg);
            continue;
        };
        let entries: Vec<&str> = p.hosts.split(',').collect();
        if entries
            .iter()
            .any(|e| e.starts_with('!') || e.contains(['*', '?']))
        {
            return Err(SshError::HostKeyNotReplaceable { line: i + 1 });
        }
        edited = true;
        let kept: Vec<&str> = entries
            .into_iter()
            .filter(|e| {
                let this = if e.starts_with("|1|") {
                    hashed_match(e, &token)
                } else {
                    e.eq_ignore_ascii_case(&token)
                };
                !this
            })
            .collect();
        // Only empty names left (`pve1,`): nothing else uses the line.
        if kept.iter().all(|e| e.is_empty()) {
            continue;
        }
        // The host field is the first field of a non-marker line; splice
        // the trimmed list in and keep every other byte.
        let start = seg.len() - seg.trim_start().len();
        out.push_str(&seg[..start]);
        out.push_str(&kept.join(","));
        out.push_str(&seg[start + p.hosts.len()..]);
    }
    if !edited {
        // Cannot happen: `Changed` came from such a line. Refuse rather than
        // append beside a key we did not remove.
        return Err(SshError::Config(
            "known_hosts: no entry with the old key to replace".into(),
        ));
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(eol);
    }
    let openssh = key
        .to_openssh()
        .map_err(|e| SshError::Protocol(e.to_string()))?;
    out.push_str(&format!("{token} {openssh}{eol}"));
    write_atomically(&target, text.as_bytes(), out.as_bytes())?;
    Ok(())
}

/// Write `bytes` to `<file>.xorp-tmp` in the same directory, fsync it, and
/// rename it over the file, keeping its permissions. Refuses if the file no
/// longer holds `was` just before the rename. The temp file is removed on
/// any failure. The caller holds `lock_for_write`, which is what makes the
/// fixed temp name safe.
fn write_atomically(target: &Path, was: &[u8], bytes: &[u8]) -> Result<(), SshError> {
    let perms = std::fs::metadata(target)?.permissions();
    let mut name = target
        .file_name()
        .ok_or_else(|| SshError::Config("known_hosts path has no file name".into()))?
        .to_os_string();
    name.push(".xorp-tmp");
    let tmp = target.with_file_name(name);
    let written = (|| -> std::io::Result<()> {
        // A leftover from an interrupted run; `create_new` then refuses to
        // follow anything planted at that name.
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.set_permissions(perms)?;
        f.sync_all()?;
        drop(f);
        if std::fs::read(target)? != was {
            return Err(std::io::Error::other(
                "known_hosts changed while it was being updated; nothing was written",
            ));
        }
        std::fs::rename(&tmp, target)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    // Make the rename itself durable. Best effort: the data is already safe.
    if let Some(dir) = target.parent()
        && let Ok(d) = File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hmac::{Hmac, KeyInit, Mac};
    use russh::keys::{Algorithm, PrivateKey, PublicKey};
    use sha1::Sha1;

    use super::*;
    use crate::host::AgentSource;

    fn key() -> PublicKey {
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone()
    }

    fn o(k: &PublicKey) -> String {
        k.to_openssh().unwrap()
    }

    fn spec(host: &str, port: u16) -> HostSpec {
        HostSpec {
            alias: host.into(),
            hostname: host.into(),
            port,
            user: "root".into(),
            identity_files: Vec::<PathBuf>::new(),
            identity_agent: AgentSource::Env,
        }
    }

    /// A `known_hosts` in its own temp dir, so the `.xorp-tmp` sibling is
    /// cleaned up with it and can be checked for.
    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(text: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("known_hosts"), text).unwrap();
            Self { dir }
        }
        fn path(&self) -> PathBuf {
            self.dir.path().join("known_hosts")
        }
        fn text(&self) -> String {
            std::fs::read_to_string(self.path()).unwrap()
        }
        fn no_tmp_left(&self) {
            assert!(
                !self.dir.path().join("known_hosts.xorp-tmp").exists(),
                "temp file left behind"
            );
        }
    }

    fn hashed(host: &str) -> String {
        let salt = [3u8; 20];
        let hash = Hmac::<Sha1>::new_from_slice(&salt)
            .unwrap()
            .chain_update(host.as_bytes())
            .finalize()
            .into_bytes();
        format!("|1|{}|{}", BASE64.encode(&salt), BASE64.encode(&hash))
    }

    #[test]
    fn replace_removes_only_this_host() {
        let (old, new, x) = (key(), key(), key());
        let fx = Fixture::new(&format!("# comment\npve1 {}\nother {}\n\n", o(&old), o(&x)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(
            fx.text(),
            format!("# comment\nother {}\n\npve1 {}\n", o(&x), o(&new))
        );
        assert_eq!(
            check_host_key(&fx.path(), &spec("pve1", 22), &new).unwrap(),
            HostKeyStatus::Trusted
        );
        fx.no_tmp_left();
    }

    #[test]
    fn replace_hashed_entry() {
        let (old, new, x) = (key(), key(), key());
        let fx = Fixture::new(&format!(
            "{} {}\nother {}\n",
            hashed("10.0.0.5"),
            o(&old),
            o(&x)
        ));
        replace_host_key(&fx.path(), &spec("10.0.0.5", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(
            fx.text(),
            format!("other {}\n10.0.0.5 {}\n", o(&x), o(&new))
        );
    }

    #[test]
    fn replace_trims_comma_list() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1,10.0.0.5 {}\n", o(&old)));
        replace_host_key(&fx.path(), &spec("10.0.0.5", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(
            fx.text(),
            format!("pve1 {}\n10.0.0.5 {}\n", o(&old), o(&new))
        );
        // pve1 still has its old key.
        assert_eq!(
            check_host_key(&fx.path(), &spec("pve1", 22), &old).unwrap(),
            HostKeyStatus::Trusted
        );
    }

    #[test]
    fn replace_trims_comma_list_keeps_spacing_and_comment() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("  a,PVE1,b\t{}   root@pve1 # note\n", o(&old)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(
            fx.text(),
            format!("  a,b\t{}   root@pve1 # note\npve1 {}\n", o(&old), o(&new))
        );
    }

    #[test]
    fn replace_refuses_wildcard() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("10.0.0.* {}\n", o(&old)));
        let before = fx.text();
        let err = replace_host_key(&fx.path(), &spec("10.0.0.5", 22), &fingerprint(&old), &new)
            .unwrap_err();
        assert!(
            matches!(err, SshError::HostKeyNotReplaceable { line: 1 }),
            "{err:?}"
        );
        assert_eq!(fx.text(), before);
        fx.no_tmp_left();
    }

    #[test]
    fn replace_refuses_wildcard_even_beside_an_exact_line() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1 {0}\n# x\npve1,pve? {0}\n", o(&old)));
        let before = fx.text();
        let err =
            replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(
            matches!(err, SshError::HostKeyNotReplaceable { line: 3 }),
            "{err:?}"
        );
        assert_eq!(fx.text(), before);
    }

    #[test]
    fn replace_refuses_negated_pattern() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1,!pve2 {}\n", o(&old)));
        let before = fx.text();
        let err =
            replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(
            matches!(err, SshError::HostKeyNotReplaceable { line: 1 }),
            "{err:?}"
        );
        assert_eq!(fx.text(), before);
    }

    #[test]
    fn replace_refuses_revoked() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1 {}\n@revoked * {}\n", o(&old), o(&new)));
        let before = fx.text();
        let err =
            replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(
            matches!(err, SshError::HostKeyRevoked { line: 2, .. }),
            "{err:?}"
        );
        assert_eq!(fx.text(), before);
        fx.no_tmp_left();
    }

    #[test]
    fn replace_requires_shown_fingerprint() {
        let (old, new, shown) = (key(), key(), key());
        let fx = Fixture::new(&format!("pve1 {}\n", o(&old)));
        let before = fx.text();
        let err = replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&shown), &new)
            .unwrap_err();
        match err {
            SshError::HostKeyChanged {
                known_fingerprint,
                presented_fingerprint,
                line,
                key,
                key_type,
            } => {
                assert_eq!(known_fingerprint, fingerprint(&old));
                assert_eq!(presented_fingerprint, fingerprint(&new));
                assert_eq!(line, 1);
                assert_eq!(*key, new);
                assert_eq!(key_type, "ssh-ed25519");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fx.text(), before);
        fx.no_tmp_left();
    }

    #[test]
    fn replace_when_old_entry_is_gone_is_unknown_not_trusted() {
        let (old, new) = (key(), key());
        let fx = Fixture::new("other-host ssh-ed25519 AAAA\n");
        let before = fx.text();
        let err =
            replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(matches!(err, SshError::UnknownHostKey { .. }), "{err:?}");
        assert_eq!(fx.text(), before);
    }

    #[test]
    fn replace_already_trusted_is_ok_and_writes_nothing() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1 {}\npve1 {}\n", o(&new), o(&old)));
        let before = fx.text();
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(fx.text(), before);
    }

    #[test]
    fn replace_keeps_crlf() {
        let (old, new, x) = (key(), key(), key());
        let fx = Fixture::new(&format!("# c\r\npve1 {}\r\nother {}\r\n", o(&old), o(&x)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(
            fx.text(),
            format!("# c\r\nother {}\r\npve1 {}\r\n", o(&x), o(&new))
        );
    }

    #[test]
    fn replace_adds_missing_final_newline() {
        let (old, new, x) = (key(), key(), key());
        let fx = Fixture::new(&format!("pve1 {}\nother {}", o(&old), o(&x)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(fx.text(), format!("other {}\npve1 {}\n", o(&x), o(&new)));
    }

    #[test]
    fn replace_non_default_port() {
        let (old, new, p22) = (key(), key(), key());
        let fx = Fixture::new(&format!(
            "[10.0.0.5]:2222 {}\n10.0.0.5 {}\n",
            o(&old),
            o(&p22)
        ));
        replace_host_key(
            &fx.path(),
            &spec("10.0.0.5", 2222),
            &fingerprint(&old),
            &new,
        )
        .unwrap();
        assert_eq!(
            fx.text(),
            format!("10.0.0.5 {}\n[10.0.0.5]:2222 {}\n", o(&p22), o(&new))
        );
    }

    #[test]
    fn replace_keeps_other_key_types_for_the_host() {
        let (old, new) = (key(), key());
        let ecdsa = PrivateKey::random(
            &mut rand::rng(),
            Algorithm::Ecdsa {
                curve: russh::keys::EcdsaCurve::NistP256,
            },
        )
        .unwrap()
        .public_key()
        .clone();
        let fx = Fixture::new(&format!("pve1 {}\npve1 {}\n", o(&ecdsa), o(&old)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(fx.text(), format!("pve1 {}\npve1 {}\n", o(&ecdsa), o(&new)));
        assert_eq!(
            check_host_key(&fx.path(), &spec("pve1", 22), &ecdsa).unwrap(),
            HostKeyStatus::Trusted
        );
    }

    #[test]
    fn replace_removes_line_left_with_only_empty_names() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1, {}\n", o(&old)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(fx.text(), format!("pve1 {}\n", o(&new)));
    }

    #[cfg(unix)]
    #[test]
    fn replace_keeps_permissions_and_replaces_stale_tmp() {
        use std::os::unix::fs::PermissionsExt;
        for mode in [0o600, 0o644] {
            let (old, new) = (key(), key());
            let fx = Fixture::new(&format!("pve1 {}\n", o(&old)));
            std::fs::set_permissions(fx.path(), std::fs::Permissions::from_mode(mode)).unwrap();
            std::fs::write(fx.dir.path().join("known_hosts.xorp-tmp"), "stale").unwrap();
            replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
            let got = std::fs::metadata(fx.path()).unwrap().permissions().mode() & 0o7777;
            assert_eq!(got, mode);
            fx.no_tmp_left();
        }
    }

    #[cfg(unix)]
    #[test]
    fn replace_writes_through_a_symlink() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("pve1 {}\n", o(&old)));
        let link = fx.dir.path().join("link");
        std::os::unix::fs::symlink(fx.path(), &link).unwrap();
        replace_host_key(&link, &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fx.text(), format!("pve1 {}\n", o(&new)));
    }
    #[test]
    fn concurrent_replaces_both_land() {
        for _ in 0..25 {
            let (old_a, old_b, new_a, new_b) = (key(), key(), key(), key());
            let fx = Fixture::new(&format!("a {}\nb {}\n", o(&old_a), o(&old_b)));
            let path = fx.path();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                let runs = [("a", &old_a, &new_a), ("b", &old_b, &new_b)].map(|(h, old, new)| {
                    let (path, barrier) = (&path, &barrier);
                    s.spawn(move || {
                        barrier.wait();
                        replace_host_key(path, &spec(h, 22), &fingerprint(old), new)
                    })
                });
                for r in runs {
                    r.join().unwrap().unwrap();
                }
            });
            let text = fx.text();
            assert_eq!(text.lines().count(), 2, "{text}");
            assert!(text.ends_with('\n'));
            for (h, new) in [("a", &new_a), ("b", &new_b)] {
                assert!(text.contains(&format!("{h} {}\n", o(new))), "{text}");
                assert_eq!(
                    check_host_key(&path, &spec(h, 22), new).unwrap(),
                    HostKeyStatus::Trusted
                );
            }
            fx.no_tmp_left();
        }
    }

    #[test]
    fn concurrent_trust_and_replace_both_land() {
        for _ in 0..25 {
            let (old, new, fresh) = (key(), key(), key());
            let fx = Fixture::new(&format!("a {}\n", o(&old)));
            let path = fx.path();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                let r = s.spawn(|| {
                    barrier.wait();
                    replace_host_key(&path, &spec("a", 22), &fingerprint(&old), &new)
                });
                let t = s.spawn(|| {
                    barrier.wait();
                    trust_host_key(&path, &spec("b", 22), &fresh)
                });
                r.join().unwrap().unwrap();
                t.join().unwrap().unwrap();
            });
            assert_eq!(
                check_host_key(&path, &spec("a", 22), &new).unwrap(),
                HostKeyStatus::Trusted
            );
            assert_eq!(
                check_host_key(&path, &spec("b", 22), &fresh).unwrap(),
                HostKeyStatus::Trusted
            );
            assert_eq!(fx.text().lines().count(), 2, "{}", fx.text());
            fx.no_tmp_left();
        }
    }

    #[test]
    fn replace_keeps_cert_authority_line_byte_exact() {
        let (old, new, ca) = (key(), key(), key());
        let ca_line = format!("@cert-authority  *.lan,pve1 {}  ca@lan\n", o(&ca));
        let fx = Fixture::new(&format!("{ca_line}pve1 {}\n", o(&old)));
        replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(fx.text(), format!("{ca_line}pve1 {}\n", o(&new)));
    }

    #[test]
    fn replace_trims_comma_list_in_crlf_file() {
        let (old, new) = (key(), key());
        let fx = Fixture::new(&format!("# c\r\npve1,10.0.0.5 {} note\r\n", o(&old)));
        replace_host_key(&fx.path(), &spec("10.0.0.5", 22), &fingerprint(&old), &new).unwrap();
        assert_eq!(
            fx.text(),
            format!("# c\r\npve1 {} note\r\n10.0.0.5 {}\r\n", o(&old), o(&new))
        );
    }

    #[test]
    fn replace_on_missing_or_empty_file_is_unknown_and_creates_nothing() {
        let (old, new) = (key(), key());
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("known_hosts");
        let err =
            replace_host_key(&missing, &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(matches!(err, SshError::UnknownHostKey { .. }), "{err:?}");
        assert!(!missing.exists());
        let gone = dir.path().join("nope").join("known_hosts");
        let err = replace_host_key(&gone, &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(matches!(err, SshError::UnknownHostKey { .. }), "{err:?}");
        assert!(!dir.path().join("nope").exists());

        let fx = Fixture::new("");
        let err =
            replace_host_key(&fx.path(), &spec("pve1", 22), &fingerprint(&old), &new).unwrap_err();
        assert!(matches!(err, SshError::UnknownHostKey { .. }), "{err:?}");
        assert_eq!(fx.text(), "");
        assert_eq!(std::fs::read_dir(fx.dir.path()).unwrap().count(), 1);
    }
}
