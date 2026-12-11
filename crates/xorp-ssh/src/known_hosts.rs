//! Host key verification against an OpenSSH `known_hosts` file.
//!
//! russh's own `known_hosts` helpers miscount line numbers (comment lines are
//! skipped without advancing the counter) and write a stray blank line into an
//! empty file, so reading and appending are done here. Supports plain names,
//! `[host]:port`, comma lists, `*`/`?` globs with `!` negation, and hashed
//! `|1|salt|hash` entries (HMAC-SHA1, as OpenSSH writes them).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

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

/// `(normal, revoked)` `(1-based line, key)` entries that apply to `host`.
fn matching_keys(path: &Path, host: &str) -> Result<(Entries, Entries), SshError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((vec![], vec![])),
        Err(e) => return Err(e.into()),
    };
    let mut out = vec![];
    let mut revoked = vec![];
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.split_whitespace().peekable();
        let is_revoked = match f.peek() {
            Some(&"@revoked") => {
                f.next();
                true
            }
            // @cert-authority is not a plain host key.
            Some(m) if m.starts_with('@') => continue,
            _ => false,
        };
        let (Some(hosts), Some(_algo), Some(b64)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if host_field_matches(hosts, host)
            && let Ok(key) = parse_public_key_base64(b64)
        {
            if is_revoked {
                revoked.push((i + 1, key));
            } else {
                out.push((i + 1, key));
            }
        }
    }
    Ok((out, revoked))
}

pub fn check_host_key(
    known_hosts: &Path,
    spec: &HostSpec,
    key: &PublicKey,
) -> Result<HostKeyStatus, SshError> {
    let (entries, revoked) = matching_keys(known_hosts, &host_token(spec))?;
    // Revoked wins over everything, wherever it appears in the file.
    if let Some((line, _)) = revoked.iter().find(|(_, k)| k == key) {
        return Ok(HostKeyStatus::Revoked { line: *line });
    }
    if entries.iter().any(|(_, k)| k == key) {
        return Ok(HostKeyStatus::Trusted);
    }
    // Same algorithm, different key: changed. A different algorithm is just unknown.
    if let Some((line, known)) = entries
        .iter()
        .find(|(_, k)| k.algorithm() == key.algorithm())
    {
        return Ok(HostKeyStatus::Changed {
            known_fingerprint: fingerprint(known),
            line: *line,
        });
    }
    Ok(HostKeyStatus::Unknown)
}

/// Append the key to known_hosts. Never rewrites existing lines.
pub fn trust_host_key(
    known_hosts: &Path,
    spec: &HostSpec,
    key: &PublicKey,
) -> Result<(), SshError> {
    // Never offer a one-click accept of a changed or revoked key.
    match check_host_key(known_hosts, spec, key)? {
        HostKeyStatus::Revoked { line } => {
            return Err(SshError::HostKeyRevoked {
                fingerprint: fingerprint(key),
                line,
            });
        }
        HostKeyStatus::Changed {
            known_fingerprint,
            line,
        } => {
            return Err(SshError::HostKeyChanged {
                known_fingerprint,
                presented_fingerprint: fingerprint(key),
                line,
            });
        }
        HostKeyStatus::Trusted => return Ok(()),
        HostKeyStatus::Unknown => {}
    }
    if let Some(parent) = known_hosts.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let existing = std::fs::read(known_hosts).unwrap_or_default();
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
        .open(known_hosts)?
        .write_all(line.as_bytes())?;
    Ok(())
}
