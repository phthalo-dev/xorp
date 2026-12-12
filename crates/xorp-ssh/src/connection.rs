//! A live SSH session: host key verification, public key auth, PTY channels.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Handle};
use russh::keys::agent::client::AgentClient;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use xorp_terminal::TermSize;

use crate::channel::{self, ExecOutput, PtyChannel};
use crate::error::SshError;
use crate::host::{AgentSource, HostSpec};
use crate::known_hosts::{HostKeyStatus, check_host_key, fingerprint};

/// Send a keepalive after this much silence from the server.
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
/// Unanswered keepalives before the session is declared dead.
const KEEPALIVE_MAX: usize = 3;
/// Defaults tried after `HostSpec::identity_files`, relative to the home dir.
const DEFAULT_IDENTITIES: [&str; 3] = [".ssh/id_ed25519", ".ssh/id_ecdsa", ".ssh/id_rsa"];
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectOptions {
    /// Offer the identities held by the SSH agent first: the one named by
    /// `HostSpec::identity_agent`, by default the one at `$SSH_AUTH_SOCK`.
    pub use_agent: bool,
    /// After `HostSpec::identity_files`, also try `~/.ssh/id_{ed25519,ecdsa,rsa}`.
    pub use_default_identities: bool,
    /// Limit on TCP connect, handshake and authentication together.
    pub connect_timeout: Duration,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            use_agent: true,
            use_default_identities: true,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
        }
    }
}

pub(crate) struct ClientHandler {
    spec: HostSpec,
    known_hosts: PathBuf,
    /// The host key verdict, so `connect` can return it instead of russh's
    /// generic "unknown key" error.
    rejection: Arc<Mutex<Option<SshError>>>,
}

impl ClientHandler {
    fn verdict(&self, key: &PublicKeyOrCertificate) -> Result<(), SshError> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            // Never advertised (russh's `host_key_certificates` is empty).
            return Err(SshError::Protocol(
                "server presented a host certificate, which is not supported".into(),
            ));
        };
        match check_host_key(&self.known_hosts, &self.spec, key)? {
            HostKeyStatus::Trusted => Ok(()),
            HostKeyStatus::Unknown => Err(SshError::UnknownHostKey {
                fingerprint: fingerprint(key),
                key: Box::new(key.clone()),
            }),
            HostKeyStatus::Changed {
                known_fingerprint,
                line,
            } => Err(SshError::HostKeyChanged {
                known_fingerprint,
                presented_fingerprint: fingerprint(key),
                line,
            }),
            HostKeyStatus::Revoked { line } => Err(SshError::HostKeyRevoked {
                fingerprint: fingerprint(key),
                line,
            }),
        }
    }
}

impl client::Handler for ClientHandler {
    type Error = SshError;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, SshError> {
        match self.verdict(key) {
            Ok(()) => Ok(true),
            Err(e) => {
                if let Ok(mut slot) = self.rejection.lock() {
                    *slot = Some(e);
                }
                Ok(false)
            }
        }
    }
}

/// An authenticated SSH session. Channels opened from it keep the session
/// alive on their own, so this may be dropped while they are in use.
#[derive(Clone)]
pub struct SshConnection {
    handle: Arc<Handle<ClientHandler>>,
}

impl SshConnection {
    /// Connect, verify the host key against `known_hosts`, and authenticate
    /// with the agent, then key files. Must run inside a tokio runtime.
    pub async fn connect(spec: &HostSpec, known_hosts: &Path) -> Result<Self, SshError> {
        Self::connect_with(spec, known_hosts, ConnectOptions::default()).await
    }

    /// Errors with `Protocol("connection timed out")` once
    /// `opts.connect_timeout` has passed.
    pub async fn connect_with(
        spec: &HostSpec,
        known_hosts: &Path,
        opts: ConnectOptions,
    ) -> Result<Self, SshError> {
        tokio::time::timeout(
            opts.connect_timeout,
            Self::connect_untimed(spec, known_hosts, opts),
        )
        .await
        .unwrap_or_else(|_| Err(SshError::Protocol("connection timed out".into())))
    }

    async fn connect_untimed(
        spec: &HostSpec,
        known_hosts: &Path,
        opts: ConnectOptions,
    ) -> Result<Self, SshError> {
        let config = Arc::new(client::Config {
            keepalive_interval: Some(KEEPALIVE_INTERVAL),
            keepalive_max: KEEPALIVE_MAX,
            nodelay: true,
            ..Default::default()
        });
        let rejection = Arc::new(Mutex::new(None));
        let handler = ClientHandler {
            spec: spec.clone(),
            known_hosts: known_hosts.to_path_buf(),
            rejection: rejection.clone(),
        };
        let addr = (spec.hostname.as_str(), spec.port);
        let mut handle = match client::connect(config, addr, handler).await {
            Ok(h) => h,
            Err(e) => {
                let stashed = rejection.lock().ok().and_then(|mut s| s.take());
                return Err(stashed.unwrap_or(e));
            }
        };
        authenticate(&mut handle, spec, opts).await?;
        Ok(Self {
            handle: Arc::new(handle),
        })
    }

    /// Open a session channel with an `xterm-256color` PTY and start the
    /// login shell (`None`) or `command`. Must run inside a tokio runtime.
    pub async fn open_pty(
        &self,
        size: TermSize,
        command: Option<&str>,
    ) -> Result<PtyChannel, SshError> {
        channel::open(self.handle.clone(), Some(size), command).await
    }

    /// Run `command` without a PTY and collect its output. Waits for the
    /// channel to close, not just EOF. Gives up after 10 s, then spends at most
    /// 2 s more closing the channel, so it returns within about 12 s; each output
    /// stream is capped at 1 MiB (see [`ExecOutput`]). The channel is closed
    /// on every exit path, including timeout.
    pub async fn exec(&self, command: &str) -> Result<ExecOutput, SshError> {
        channel::exec(self.handle.clone(), command, channel::EXEC_TIMEOUT).await
    }

    /// [`exec`](Self::exec) with a custom timeout. Exposed for tests.
    #[cfg(feature = "test-util")]
    #[doc(hidden)]
    pub async fn exec_with_timeout(
        &self,
        command: &str,
        timeout: Duration,
    ) -> Result<ExecOutput, SshError> {
        channel::exec(self.handle.clone(), command, timeout).await
    }

    /// Run `command` on a channel with no PTY, with the same events and close
    /// semantics as [`open_pty`](Self::open_pty); `resize` is a no-op.
    pub async fn open_stream(&self, command: &str) -> Result<PtyChannel, SshError> {
        channel::open(self.handle.clone(), None, Some(command)).await
    }

    /// Whether the underlying SSH session has ended.
    pub fn is_closed(&self) -> bool {
        self.handle.is_closed()
    }
}

/// Agent identities, then each identity file. Stops at the first success.
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    spec: &HostSpec,
    opts: ConnectOptions,
) -> Result<(), SshError> {
    let user = spec.user.as_str();
    let mut tried = Vec::new();
    let mut server_methods = Vec::new();
    let failed = |tried, server_methods| SshError::AuthFailed {
        user: spec.user.clone(),
        port: spec.port,
        tried,
        server_methods,
    };
    // Only an RSA key uses this; asked lazily since it waits for EXT_INFO.
    let mut rsa_hash: Option<Option<HashAlg>> = None;

    if opts.use_agent
        && let Some(mut agent) = connect_agent(&spec.identity_agent).await
    {
        let identities = agent.request_identities().await.unwrap_or_default();
        for id in identities {
            let key = id.public_key().into_owned();
            let hash = if key.algorithm().is_rsa() {
                rsa_hash_for(handle, &mut rsa_hash).await
            } else {
                None
            };
            let label = match id.comment() {
                "" => format!("agent: {}", fingerprint(&key)),
                c => format!("agent: {c}"),
            };
            match handle
                .authenticate_publickey_with(user, key, hash, &mut agent)
                .await
            {
                Ok(AuthResult::Success) => return Ok(()),
                Ok(AuthResult::Failure {
                    remaining_methods, ..
                }) => {
                    server_methods = method_names(&remaining_methods);
                    tried.push(label);
                }
                Err(e) => tried.push(format!("{label} ({e})")),
            }
            if handle.is_closed() {
                return Err(failed(tried, server_methods));
            }
        }
    }

    for path in identity_paths(spec, opts.use_default_identities) {
        if !path.exists() {
            continue;
        }
        let shown = path.display().to_string();
        let key = match load_secret_key(&path, None) {
            Ok(key) => key,
            Err(russh::keys::Error::KeyIsEncrypted) => {
                tried.push(format!("{shown} (encrypted, skipped)"));
                continue;
            }
            Err(e) => {
                tried.push(format!("{shown} (unreadable: {e})"));
                continue;
            }
        };
        let hash = if key.algorithm().is_rsa() {
            rsa_hash_for(handle, &mut rsa_hash).await
        } else {
            None
        };
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        match handle.authenticate_publickey(user, key).await {
            Ok(AuthResult::Success) => return Ok(()),
            Ok(AuthResult::Failure {
                remaining_methods, ..
            }) => {
                server_methods = method_names(&remaining_methods);
                tried.push(shown);
            }
            Err(e) => {
                tried.push(format!("{shown} ({e})"));
                if handle.is_closed() {
                    break;
                }
            }
        }
    }
    Err(failed(tried, server_methods))
}

fn method_names(methods: &russh::MethodSet) -> Vec<String> {
    methods.iter().map(String::from).collect()
}

/// The agent `source` names, or `None` if there is none or it is unreachable.
async fn connect_agent(source: &AgentSource) -> Option<AgentClient<tokio::net::UnixStream>> {
    match source {
        AgentSource::Env => AgentClient::connect_env().await.ok(),
        AgentSource::Path(path) => AgentClient::connect_uds(path).await.ok(),
        AgentSource::None => None,
    }
}

async fn rsa_hash_for(
    handle: &Handle<ClientHandler>,
    cache: &mut Option<Option<HashAlg>>,
) -> Option<HashAlg> {
    if cache.is_none() {
        // `None` from the server (no server-sig-algs) means plain ssh-rsa.
        let best = handle.best_supported_rsa_hash().await.ok().flatten();
        *cache = Some(best.flatten());
    }
    cache.flatten()
}

/// `identity_files`, then (if wanted) the OpenSSH defaults, without duplicates.
fn identity_paths(spec: &HostSpec, with_defaults: bool) -> Vec<PathBuf> {
    let defaults: Vec<PathBuf> = dirs::home_dir()
        .filter(|_| with_defaults)
        .map(|home| DEFAULT_IDENTITIES.iter().map(|p| home.join(p)).collect())
        .unwrap_or_default();
    let mut out: Vec<PathBuf> = Vec::new();
    for p in spec.identity_files.iter().cloned().chain(defaults) {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}
