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
    /// Where to find the SSH agent (`IdentityAgent` in the config).
    pub identity_agent: AgentSource,
}

/// The SSH agent to use, from ssh_config's `IdentityAgent`.
///
/// An enum rather than `Option<PathBuf>` because "unset" (use
/// `$SSH_AUTH_SOCK`) and `none` (no agent at all) are different requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AgentSource {
    /// `$SSH_AUTH_SOCK`: no `IdentityAgent`, or `IdentityAgent SSH_AUTH_SOCK`.
    #[default]
    Env,
    /// A Unix socket path, `~` expanded and quotes stripped (1Password,
    /// Secretive). `$VAR` values resolve here too, or to `None` when unset.
    Path(PathBuf),
    /// `IdentityAgent none`: do not use an agent.
    None,
}

impl AgentSource {
    fn from_config(value: &str) -> Self {
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        match value {
            "" | "SSH_AUTH_SOCK" | "$SSH_AUTH_SOCK" | "${SSH_AUTH_SOCK}" => Self::Env,
            v if v.eq_ignore_ascii_case("none") => Self::None,
            v if v.starts_with('$') => {
                let name = v.trim_start_matches('$');
                let name = name
                    .strip_prefix('{')
                    .and_then(|n| n.strip_suffix('}'))
                    .unwrap_or(name);
                match std::env::var_os(name) {
                    Some(path) if !path.is_empty() => Self::Path(PathBuf::from(path)),
                    _ => Self::None,
                }
            }
            v => Self::Path(expand_tilde(PathBuf::from(v))),
        }
    }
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
    let identity_agent = params
        .as_ref()
        .and_then(|p| p.identity_agent.as_deref())
        .map(AgentSource::from_config)
        .unwrap_or_default();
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
        identity_agent,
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

/// Splits `[user@]host[:port]` (`[v6]:port` for IPv6) into its parts.
pub type ParsedInput = (Option<String>, String, Option<u16>);

pub fn parse_input(input: &str) -> Result<ParsedInput, SshError> {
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
