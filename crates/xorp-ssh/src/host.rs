//! Turn user input (`pve1`, `root@10.0.0.5:2222`, an ssh_config alias) into a [`HostSpec`].

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use ssh2_config::{ParseRule, SshConfig};

use crate::error::SshError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSpec {
    /// The host part of the input, as the user typed it.
    pub alias: String,
    /// Resolved address (`HostName` from the config, else the alias).
    pub hostname: String,
    pub port: u16,
    pub user: String,
    pub identity_files: Vec<PathBuf>,
}

/// Resolve `input` against an optional ssh config file.
///
/// `None` (or a path that does not exist) means "no config"; this never reads
/// `~/.ssh/config` implicitly, the caller passes that path if wanted.
/// Precedence: input (`user@`, `:port`) > config > defaults (`root`, 22).
pub fn resolve_host(input: &str, ssh_config: Option<&Path>) -> Result<HostSpec, SshError> {
    let (in_user, host, in_port) = parse_input(input)?;

    let params = match ssh_config {
        Some(path) if path.exists() => {
            let mut reader = BufReader::new(File::open(path)?);
            let cfg = SshConfig::default()
                .parse(&mut reader, ParseRule::STRICT)
                .map_err(|e| SshError::Config(e.to_string()))?;
            Some(cfg.query(&host))
        }
        _ => None,
    };

    let hostname = params
        .as_ref()
        .and_then(|p| p.host_name.clone())
        .unwrap_or_else(|| host.clone());
    let port = in_port
        .or_else(|| params.as_ref().and_then(|p| p.port))
        .unwrap_or(22);
    let user = in_user
        .or_else(|| params.as_ref().and_then(|p| p.user.clone()))
        .unwrap_or_else(|| "root".to_string());
    let identity_files = params
        .and_then(|p| p.identity_file)
        .unwrap_or_default()
        .into_iter()
        .map(expand_tilde)
        .collect();

    Ok(HostSpec {
        alias: host,
        hostname,
        port,
        user,
        identity_files,
    })
}

fn expand_tilde(path: PathBuf) -> PathBuf {
    if let Ok(rest) = path.strip_prefix("~")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    path
}

type ParsedInput = (Option<String>, String, Option<u16>);

fn parse_input(input: &str) -> Result<ParsedInput, SshError> {
    let input = input.trim();
    let (user, rest) = match input.rsplit_once('@') {
        Some((u, r)) if !u.is_empty() => (Some(u.to_string()), r),
        Some(_) => return Err(SshError::Config(format!("empty user in {input:?}"))),
        None => (None, input),
    };
    let bad_port = |p: &str| SshError::Config(format!("invalid port {p:?}"));
    let (host, port) = if let Some(inner) = rest.strip_prefix('[') {
        // [v6]:port or [v6]
        let (h, tail) = inner
            .split_once(']')
            .ok_or_else(|| SshError::Config(format!("unterminated [ in {input:?}")))?;
        match tail.strip_prefix(':') {
            Some(p) => (h, Some(p.parse().map_err(|_| bad_port(p))?)),
            None if tail.is_empty() => (h, None),
            None => return Err(SshError::Config(format!("invalid host {input:?}"))),
        }
    } else if rest.matches(':').count() == 1 {
        let (h, p) = rest.split_once(':').unwrap();
        (h, Some(p.parse().map_err(|_| bad_port(p))?))
    } else {
        // no colon, or a bare IPv6 literal
        (rest, None)
    };
    if host.is_empty() {
        return Err(SshError::Config("empty host".into()));
    }
    Ok((user, host.to_string(), port))
}
