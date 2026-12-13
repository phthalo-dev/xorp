//! Opening SSH sessions for the UI, and turning their errors into text.
//!
//! Every session reaches SSH through an [`SshEnv`]: the known_hosts file it
//! checks and writes, the ssh_config it resolves hosts against, and the
//! connector that opens a connection. The app installs [`SshEnv::system`]
//! as a GPUI global (see `Workspace::with_env`); tests install one over a
//! temporary known_hosts and a fake connector, so they never read or write
//! the user's `~/.ssh` and never reach the network.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use gpui::App;
use xorp_ssh::{
    ExecOutput, HostSpec, PtyChannel, PublicKey, SshConnection, SshError, replace_host_key,
    resolve_host, trust_host_key,
};
use xorp_terminal::TermSize;

use crate::runtime;

/// `SshConnection::connect_with`'s timeout error.
const TIMED_OUT: &str = "connection timed out";

/// A connect attempt, as a [`Connector`] returns it.
pub type ConnectFuture = Pin<Box<dyn Future<Output = Result<SshConnection, SshError>> + Send>>;

/// Opens an authenticated connection to a spec, checking its host key
/// against the known_hosts file given. Runs on the tokio runtime.
pub type Connector = Arc<dyn Fn(HostSpec, PathBuf) -> ConnectFuture + Send + Sync>;

/// How the app's SSH sessions reach SSH: see the module docs. Cheap to
/// clone.
#[derive(Clone)]
pub struct SshEnv {
    /// `None` without a home directory: every connect then fails.
    known_hosts: Option<PathBuf>,
    ssh_config: Option<PathBuf>,
    connector: Connector,
}

impl gpui::Global for SshEnv {}

impl SshEnv {
    /// The user's `~/.ssh/known_hosts` and `~/.ssh/config`, and real
    /// connections.
    pub fn system() -> Self {
        let ssh = dirs::home_dir().map(|home| home.join(".ssh"));
        Self {
            known_hosts: ssh.as_ref().map(|ssh| ssh.join("known_hosts")),
            ssh_config: ssh.map(|ssh| ssh.join("config")),
            connector: Arc::new(|spec, known_hosts| {
                Box::pin(async move { SshConnection::connect(&spec, &known_hosts).await })
            }),
        }
    }

    /// Over `known_hosts`, resolving against `ssh_config` (`None`: no
    /// config), connecting through `connector`.
    pub fn new(known_hosts: PathBuf, ssh_config: Option<PathBuf>, connector: Connector) -> Self {
        Self {
            known_hosts: Some(known_hosts),
            ssh_config,
            connector,
        }
    }

    /// The installed environment. Off tests, the system one if none was
    /// installed; a test that forgot to install one panics rather than
    /// touch the user's `~/.ssh`.
    pub fn global(cx: &App) -> Self {
        match cx.try_global::<Self>() {
            Some(env) => env.clone(),
            None if cfg!(test) => panic!("install an SshEnv: tests never use the user's ~/.ssh"),
            None => Self::system(),
        }
    }

    pub fn known_hosts(&self) -> Result<PathBuf, SshError> {
        self.known_hosts
            .clone()
            .ok_or_else(|| SshError::Config("no home directory".into()))
    }

    /// Resolve `input` against the ssh_config.
    pub fn resolve(&self, input: &str) -> Result<HostSpec, SshError> {
        resolve_host(input, self.ssh_config.as_deref())
    }

    /// Connect to `spec` through the connector. Must run on tokio.
    pub fn connect(&self, spec: &HostSpec) -> ConnectFuture {
        match self.known_hosts() {
            Ok(path) => (self.connector)(spec.clone(), path),
            Err(e) => Box::pin(async move { Err(e) }),
        }
    }
}

async fn open(env: SshEnv, spec: HostSpec, size: TermSize) -> Result<PtyChannel, SshError> {
    let connection = env.connect(&spec).await?;
    connection.open_pty(size, None).await
}

/// Connect and open a login shell PTY on the tokio runtime. Await the
/// result from a GPUI task.
pub fn spawn_open(
    env: SshEnv,
    spec: HostSpec,
    size: TermSize,
) -> impl Future<Output = Result<PtyChannel, SshError>> {
    on_tokio(open(env, spec, size))
}

/// Opens a login shell PTY on `connection`, on the tokio runtime.
pub fn spawn_open_pty(
    connection: SshConnection,
    size: TermSize,
) -> impl Future<Output = Result<PtyChannel, SshError>> {
    on_tokio(async move { connection.open_pty(size, None).await })
}

/// Connect and authenticate on the tokio runtime, without opening a channel:
/// the node probes tmux and opens its own. Await from a GPUI task.
pub fn spawn_connect(
    env: SshEnv,
    spec: HostSpec,
) -> impl Future<Output = Result<SshConnection, SshError>> {
    on_tokio(async move { env.connect(&spec).await })
}

/// A host key the user was asked about, and what accepting it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NewHostKey {
    /// Not in known_hosts: accepting appends it (`trust_host_key`).
    Unknown(Box<PublicKey>),
    /// Different from known_hosts' key, whose fingerprint the user was
    /// shown as `old`: accepting replaces that entry (`replace_host_key`).
    Changed { old: String, key: Box<PublicKey> },
}

/// Writes the accepted key to known_hosts on a blocking thread (both
/// writers wait on a process lock and a file lock), then connects. A file
/// changed underneath since the prompt comes back as the error the prompt
/// needs again (`HostKeyChanged` with the new values, `UnknownHostKey`).
async fn accept_and_connect(
    env: SshEnv,
    spec: HostSpec,
    new: NewHostKey,
) -> Result<SshConnection, SshError> {
    let path = env.known_hosts()?;
    let write_spec = spec.clone();
    tokio::task::spawn_blocking(move || match &new {
        NewHostKey::Unknown(key) => trust_host_key(&path, &write_spec, key),
        NewHostKey::Changed { old, key } => replace_host_key(&path, &write_spec, old, key),
    })
    .await
    .unwrap_or_else(|e| {
        Err(SshError::Protocol(format!(
            "known_hosts write stopped: {e}"
        )))
    })?;
    env.connect(&spec).await
}

/// On the tokio runtime: appends `key` (unknown until now) to known_hosts,
/// then connects. Await from a GPUI task.
pub fn trust_and_connect(
    env: SshEnv,
    spec: HostSpec,
    key: Box<PublicKey>,
) -> impl Future<Output = Result<SshConnection, SshError>> {
    on_tokio(accept_and_connect(env, spec, NewHostKey::Unknown(key)))
}

/// On the tokio runtime: replaces the known_hosts entry whose fingerprint
/// is `old` with `key` (`replace_host_key`), then connects. Await from a
/// GPUI task.
pub fn replace_and_connect(
    env: SshEnv,
    spec: HostSpec,
    old: String,
    key: Box<PublicKey>,
) -> impl Future<Output = Result<SshConnection, SshError>> {
    on_tokio(accept_and_connect(
        env,
        spec,
        NewHostKey::Changed { old, key },
    ))
}

/// Runs `command` on `connection` on the tokio runtime (bounded by `exec`'s
/// own timeout). Await from a GPUI task.
pub fn spawn_exec(
    connection: SshConnection,
    command: String,
) -> impl Future<Output = Result<ExecOutput, SshError>> {
    on_tokio(async move { connection.exec(&command).await })
}

/// Runs `work` on the tokio runtime; the returned future (awaited from a
/// GPUI task) yields its result.
fn on_tokio<T: Send + 'static>(
    work: impl Future<Output = Result<T, SshError>> + Send + 'static,
) -> impl Future<Output = Result<T, SshError>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime::tokio().spawn(async move {
        let _ = tx.send(work.await);
    });
    async move {
        rx.await
            .unwrap_or_else(|_| Err(SshError::Protocol("connection task stopped".into())))
    }
}

/// The oldest tmux Xorp attaches to.
const MIN_TMUX: (u32, u32) = (3, 2);

/// Attaches (or creates) the node's `xorp` session in control mode. Run on a
/// channel without a PTY.
pub const TMUX_ATTACH: &str = "tmux -C new-session -A -s xorp";

/// What `tmux -V` says about the node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TmuxSupport {
    /// Usable; the version as tmux printed it (`3.5a`, `next-3.6`, `master`).
    Ok(String),
    Missing,
    /// Older than 3.2.
    TooOld(String),
}

/// Reads `tmux -V`'s stdout. Anything but `tmux <version>` is `Missing`; a
/// version without a readable `major.minor` (`master`) is taken as new.
pub fn parse_tmux_version(stdout: &str) -> TmuxSupport {
    let Some(version) = stdout
        .lines()
        .next()
        .and_then(|line| line.trim().strip_prefix("tmux "))
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return TmuxSupport::Missing;
    };
    let numeric = version.strip_prefix("next-").unwrap_or(version);
    match major_minor(numeric) {
        Some(found) if found < MIN_TMUX => TmuxSupport::TooOld(version.to_string()),
        _ => TmuxSupport::Ok(version.to_string()),
    }
}

/// `3.5a` → `(3, 5)`; `None` without a leading `major.minor`.
fn major_minor(version: &str) -> Option<(u32, u32)> {
    let (major, rest) = version.split_once('.')?;
    let minor_len = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    Some((major.parse().ok()?, rest[..minor_len].parse().ok()?))
}

/// The plain shell's one-line notice, or `None` when tmux is usable.
pub fn plain_hint(support: &TmuxSupport, host: &str) -> Option<String> {
    match support {
        TmuxSupport::Ok(_) => None,
        TmuxSupport::Missing => Some(format!(
            "tmux isn't installed on {host}, so this shell won't survive a disconnect. \
             Install it on the node: apt install tmux"
        )),
        TmuxSupport::TooOld(version) => Some(format!(
            "tmux {version} on {host} is too old (Xorp needs 3.2+). This is a plain shell."
        )),
    }
}

/// How a node's shell was opened.
pub enum NodeOpen {
    /// The control-mode stream of [`TMUX_ATTACH`].
    Tmux(PtyChannel),
    /// A login shell PTY at `INITIAL_SIZE`, because tmux is missing or too old.
    Plain {
        channel: PtyChannel,
        support: TmuxSupport,
    },
}

async fn open_node(
    env: SshEnv,
    connection: Option<SshConnection>,
    spec: HostSpec,
    size: TermSize,
) -> Result<(SshConnection, NodeOpen), SshError> {
    let connection = match connection {
        Some(connection) if !connection.is_closed() => connection,
        _ => env.connect(&spec).await?,
    };
    let probe = connection.exec("tmux -V").await?;
    let support = parse_tmux_version(&String::from_utf8_lossy(&probe.stdout));
    let open = match support {
        TmuxSupport::Ok(_) => NodeOpen::Tmux(connection.open_stream(TMUX_ATTACH).await?),
        support => NodeOpen::Plain {
            channel: connection.open_pty(size, None).await?,
            support,
        },
    };
    Ok((connection, open))
}

/// Bound on a whole node open (reconnect, probe, stream or PTY), so a
/// half-dead transport cannot leave the node in `Connecting`.
pub const OPEN_NODE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// `work`, or the connect timeout error (shown as "Timed out connecting to
/// {host}") once `limit` has passed.
async fn bounded<T>(
    limit: std::time::Duration,
    work: impl Future<Output = Result<T, SshError>>,
) -> Result<T, SshError> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(SshError::Protocol(TIMED_OUT.into())))
}

/// On the tokio runtime: connects to `spec` if there is no `connection` (a
/// node restored on launch) or it has closed, probes `tmux -V`, then opens
/// the control stream, or a login shell PTY of `size` when tmux is missing
/// or too old. Returns the connection used.
pub fn spawn_open_node(
    env: SshEnv,
    connection: Option<SshConnection>,
    spec: HostSpec,
    size: TermSize,
) -> impl Future<Output = Result<(SshConnection, NodeOpen), SshError>> {
    on_tokio(bounded(
        OPEN_NODE_TIMEOUT,
        open_node(env, connection, spec, size),
    ))
}

/// Why opening a session failed, as the UI acts on it.
#[derive(Debug, PartialEq, Eq)]
pub enum OpenFailure {
    /// The host key is not in known_hosts: ask, with exactly this key. Only
    /// `UnknownHostKey` lands here; a revoked key never asks.
    NeedsTrust {
        fingerprint: String,
        key: Box<PublicKey>,
    },
    /// The host key differs from known_hosts': ask, showing the `old`
    /// fingerprint on record and the `new` one presented; Trust replaces
    /// the entry with exactly `key`.
    NeedsReplace {
        old: String,
        new: String,
        key_type: String,
        key: Box<PublicKey>,
    },
    /// Anything else, as text to show.
    Failed(String),
}

impl OpenFailure {
    pub fn from_error(e: SshError, host: &str) -> Self {
        match e {
            SshError::UnknownHostKey { fingerprint, key } => Self::NeedsTrust { fingerprint, key },
            SshError::HostKeyChanged {
                known_fingerprint,
                presented_fingerprint,
                key,
                key_type,
                ..
            } => Self::NeedsReplace {
                old: known_fingerprint,
                new: presented_fingerprint,
                key_type,
                key,
            },
            e => Self::Failed(error_message(&e, host)),
        }
    }
}

/// Why a node's own (re)connect failed, as its status text, and whether the
/// host key needs the connect view: the node never prompts. An unknown or
/// changed key is only named here; Reconnect takes it to the connect view,
/// whose prompt shows the fingerprints.
pub fn node_failure(e: &SshError, host: &str) -> (String, bool) {
    match e {
        SshError::UnknownHostKey { .. } => (
            format!("Host key for {host} needs confirming — press Reconnect to review it"),
            true,
        ),
        SshError::HostKeyChanged { .. } => (error_message(e, host), true),
        e => (error_message(e, host), false),
    }
}

/// Text for the connect screen and the disconnected banner. Never includes
/// key material: only fingerprints, file paths and agent key comments.
pub fn error_message(e: &SshError, host: &str) -> String {
    match e {
        SshError::UnknownHostKey { fingerprint, .. } => host_key_prompt_message(host, fingerprint),
        // Only a user's connect shows the prompt with both fingerprints;
        // anywhere else (a restored node) this says how to get there.
        SshError::HostKeyChanged { .. } => {
            format!("The host key for {host} has changed. Reconnect to review the new key.")
        }
        SshError::HostKeyRevoked { fingerprint, line } => format!(
            "The host key for {host} ({fingerprint}) is marked @revoked at known_hosts \
             line {line}. Refusing to connect."
        ),
        SshError::HostKeyNotReplaceable { line } => format!(
            "The old key for {host} comes from a wildcard or negated (!) entry in \
             ~/.ssh/known_hosts (line {line}). Edit that line by hand."
        ),
        SshError::AuthFailed {
            user,
            port,
            tried,
            server_methods,
        } => auth_failed_message(host, user, *port, tried, server_methods),
        SshError::Protocol(msg) if msg == TIMED_OUT => format!("Timed out connecting to {host}"),
        SshError::Protocol(msg) => format!("Could not connect to {host}: {msg}"),
        SshError::Io(err) => format!("Could not connect to {host}: {err}"),
        SshError::Config(msg) => format!("SSH config error for {host}: {msg}"),
    }
}

/// Says what was tried and the command that fixes it. `input` is what the
/// user typed (`pve1`, `root@10.0.0.5:2222`); the command uses the bare host
/// so it also works for ssh_config aliases.
fn auth_failed_message(
    input: &str,
    user: &str,
    port: u16,
    tried: &[String],
    server_methods: &[String],
) -> String {
    let bare = input.rsplit_once('@').map_or(input, |(_, h)| h);
    let bare = bare.strip_suffix(&format!(":{port}")).unwrap_or(bare);
    let port_flag = if port == 22 {
        String::new()
    } else {
        format!("-p {port} ")
    };
    let copy_id = format!("ssh-copy-id {port_flag}{user}@{bare}");
    let allows = |m: &str| server_methods.iter().any(|s| s == m);

    let mut text = format!("Authentication failed for {user}@{bare}.\n");
    if tried.is_empty() {
        text.push_str(
            "No SSH keys found (none in the SSH agent or ~/.ssh).\n\
             Create one, then install it on the server (asks for its password once):\n",
        );
        text.push_str(&format!("  ssh-keygen -t ed25519\n  {copy_id}\n"));
        return text;
    }
    text.push_str("Tried:\n");
    for key in tried {
        text.push_str(&format!("  • {key}\n"));
    }
    let encrypted: Vec<&str> = tried
        .iter()
        .filter_map(|t| t.strip_suffix(" (encrypted, skipped)"))
        .collect();
    if !server_methods.is_empty() && !allows("publickey") {
        text.push_str(&format!(
            "{bare} does not accept key login (it allows: {}).\n\
             Enable PubkeyAuthentication in its sshd_config.\n",
            server_methods.join(", ")
        ));
        return text;
    }
    if encrypted.is_empty() {
        text.push_str(&format!(
            "{bare} did not accept any of these keys. \
             Install your key on it (asks for its password once):\n  {copy_id}\n"
        ));
    } else {
        text.push_str("Passphrase-protected keys are skipped. Add them to the SSH agent:\n");
        for path in &encrypted {
            text.push_str(&format!("  ssh-add {path}\n"));
        }
    }
    if allows("password") {
        text.push_str(&format!(
            "{bare} also accepts password login, which Xorp doesn't support yet.\n"
        ));
    }
    text
}

/// The host key prompt's wording.
pub fn host_key_prompt_message(host: &str, fingerprint: &str) -> String {
    format!("The authenticity of host {host} can't be established. Key fingerprint: {fingerprint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_failure_never_prompts_for_host_keys() {
        let (text, trust) = node_failure(
            &SshError::UnknownHostKey {
                fingerprint: "SHA256:abc".into(),
                key: test_key(),
            },
            "pve1",
        );
        assert_eq!(
            text,
            "Host key for pve1 needs confirming — press Reconnect to review it"
        );
        assert!(trust);

        let changed = SshError::HostKeyChanged {
            known_fingerprint: "SHA256:old".into(),
            presented_fingerprint: "SHA256:new".into(),
            line: 3,
            key: test_key(),
            key_type: "ssh-ed25519".into(),
        };
        let (text, trust) = node_failure(&changed, "pve1");
        assert_eq!(
            text,
            "The host key for pve1 has changed. Reconnect to review the new key."
        );
        assert_eq!(text, error_message(&changed, "pve1"));
        assert!(
            trust,
            "a changed key goes through the connect view, never accepted here"
        );

        let timeout = SshError::Protocol(TIMED_OUT.into());
        assert_eq!(
            node_failure(&timeout, "pve1"),
            ("Timed out connecting to pve1".to_string(), false)
        );
    }

    #[test]
    fn tmux_version_parsing() {
        let ok = |v: &str| TmuxSupport::Ok(v.into());
        assert_eq!(parse_tmux_version("tmux 3.5a\n"), ok("3.5a"));
        assert_eq!(parse_tmux_version("tmux 3.2"), ok("3.2"));
        assert_eq!(parse_tmux_version("tmux 3.10"), ok("3.10"));
        assert_eq!(parse_tmux_version("tmux next-3.6\n"), ok("next-3.6"));
        assert_eq!(parse_tmux_version("tmux master\n"), ok("master"));
        assert_eq!(
            parse_tmux_version("tmux 3.1c\n"),
            TmuxSupport::TooOld("3.1c".into())
        );
        assert_eq!(
            parse_tmux_version("tmux 2.9"),
            TmuxSupport::TooOld("2.9".into())
        );
        assert_eq!(
            parse_tmux_version("bash: tmux: command not found\n"),
            TmuxSupport::Missing
        );
        assert_eq!(parse_tmux_version(""), TmuxSupport::Missing);
        assert_eq!(parse_tmux_version("tmux \n"), TmuxSupport::Missing);
    }

    #[test]
    fn a_hung_open_times_out_with_the_connect_wording() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let hung = std::future::pending::<Result<(), SshError>>();
        let e = rt
            .block_on(bounded(std::time::Duration::from_millis(10), hung))
            .unwrap_err();
        assert_eq!(error_message(&e, "pve1"), "Timed out connecting to pve1");
        let done = rt.block_on(bounded(std::time::Duration::from_secs(5), async {
            Ok::<_, SshError>(7)
        }));
        assert_eq!(done.unwrap(), 7);
    }

    #[test]
    fn plain_hints_are_word_for_word() {
        assert_eq!(plain_hint(&TmuxSupport::Ok("3.5a".into()), "pve1"), None);
        assert_eq!(
            plain_hint(&TmuxSupport::Missing, "pve1").unwrap(),
            "tmux isn't installed on pve1, so this shell won't survive a disconnect. \
             Install it on the node: apt install tmux"
        );
        assert_eq!(
            plain_hint(&TmuxSupport::TooOld("3.1c".into()), "pve1").unwrap(),
            "tmux 3.1c on pve1 is too old (Xorp needs 3.2+). This is a plain shell."
        );
    }

    const FP: &str = "SHA256:abcdefghijklmnopqrstuvwxyz0123456789ABCDEFG";
    const OTHER: &str = "SHA256:ZYXWVUTSRQPONMLKJIHGFEDCBA9876543210zyxwvut";

    fn test_key() -> Box<xorp_ssh::PublicKey> {
        let line =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
        Box::new(xorp_ssh::PublicKey::from_openssh(line).unwrap())
    }

    #[test]
    fn unknown_host_key_needs_trust_with_the_presented_key() {
        let key = test_key();
        let e = SshError::UnknownHostKey {
            fingerprint: FP.into(),
            key: key.clone(),
        };
        match OpenFailure::from_error(e, "pve1") {
            OpenFailure::NeedsTrust {
                fingerprint,
                key: presented,
            } => {
                assert_eq!(fingerprint, FP);
                assert_eq!(presented, key);
            }
            other => panic!("expected the unknown-key prompt, got {other:?}"),
        }
    }

    #[test]
    fn changed_key_needs_replace() {
        let key = test_key();
        let changed = SshError::HostKeyChanged {
            known_fingerprint: FP.into(),
            presented_fingerprint: OTHER.into(),
            line: 7,
            key: key.clone(),
            key_type: "ssh-ed25519".into(),
        };
        assert_eq!(
            OpenFailure::from_error(changed, "pve1"),
            OpenFailure::NeedsReplace {
                old: FP.into(),
                new: OTHER.into(),
                key_type: "ssh-ed25519".into(),
                key,
            }
        );
    }

    #[test]
    fn revoked_keys_never_reach_the_prompt() {
        let revoked = SshError::HostKeyRevoked {
            fingerprint: FP.into(),
            line: 3,
        };
        let expected = error_message(&revoked, "pve1");
        assert_eq!(
            OpenFailure::from_error(revoked, "pve1"),
            OpenFailure::Failed(expected)
        );
    }

    #[test]
    fn unknown_host_key_uses_prompt_wording() {
        let e = SshError::UnknownHostKey {
            fingerprint: FP.into(),
            key: test_key(),
        };
        let msg = error_message(&e, "pve1");
        assert_eq!(
            msg,
            format!("The authenticity of host pve1 can't be established. Key fingerprint: {FP}")
        );
        assert!(!msg.contains("AAAA"), "no key material");
    }

    #[test]
    fn not_replaceable_uses_cannot_rewrite_copy() {
        let e = SshError::HostKeyNotReplaceable { line: 4 };
        assert_eq!(
            error_message(&e, "pve1"),
            "The old key for pve1 comes from a wildcard or negated (!) entry in \
             ~/.ssh/known_hosts (line 4). Edit that line by hand."
        );
    }

    #[test]
    fn changed_says_reconnect_to_review_without_manual_edit() {
        let e = SshError::HostKeyChanged {
            known_fingerprint: FP.into(),
            presented_fingerprint: OTHER.into(),
            line: 7,
            key: test_key(),
            key_type: "ssh-ed25519".into(),
        };
        let msg = error_message(&e, "pve1");
        assert_eq!(
            msg,
            "The host key for pve1 has changed. Reconnect to review the new key."
        );
        assert!(!msg.contains("manually") && !msg.contains("remove line"));
    }

    #[test]
    fn revoked_names_line_and_marker() {
        let e = SshError::HostKeyRevoked {
            fingerprint: FP.into(),
            line: 3,
        };
        let msg = error_message(&e, "pve1");
        assert!(msg.contains("@revoked at known_hosts line 3"), "{msg}");
        assert!(msg.contains(FP), "{msg}");
    }

    fn auth_failed(tried: &[&str], methods: &[&str]) -> SshError {
        SshError::AuthFailed {
            user: "root".into(),
            port: 22,
            tried: tried.iter().map(|s| s.to_string()).collect(),
            server_methods: methods.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn auth_failed_lists_keys_and_suggests_ssh_copy_id() {
        let e = auth_failed(
            &["agent: me@mac", "/Users/me/.ssh/id_ed25519"],
            &["publickey", "password"],
        );
        let msg = error_message(&e, "100.115.176.126");
        assert!(
            msg.starts_with("Authentication failed for root@100.115.176.126."),
            "{msg}"
        );
        assert!(msg.contains("  • agent: me@mac\n"), "{msg}");
        assert!(msg.contains("  • /Users/me/.ssh/id_ed25519\n"), "{msg}");
        assert!(msg.contains("ssh-copy-id root@100.115.176.126"), "{msg}");
        assert!(msg.contains("also accepts password login"), "{msg}");
        assert!(!msg.contains("ssh-add"), "{msg}");
    }

    #[test]
    fn auth_failed_strips_user_and_port_from_input() {
        let mut e = auth_failed(&["/Users/me/.ssh/id_ed25519"], &["publickey"]);
        if let SshError::AuthFailed { port, .. } = &mut e {
            *port = 2222;
        }
        let msg = error_message(&e, "root@10.0.0.5:2222");
        assert!(msg.contains("ssh-copy-id -p 2222 root@10.0.0.5\n"), "{msg}");
        assert!(!msg.contains("password login"), "{msg}");
    }

    #[test]
    fn auth_failed_with_nothing_tried_suggests_ssh_keygen() {
        let msg = error_message(&auth_failed(&[], &[]), "pve1");
        assert!(msg.contains("No SSH keys found"), "{msg}");
        assert!(msg.contains("ssh-keygen -t ed25519"), "{msg}");
        assert!(msg.contains("ssh-copy-id root@pve1"), "{msg}");
    }

    #[test]
    fn auth_failed_when_server_refuses_keys_says_so() {
        let e = auth_failed(&["/Users/me/.ssh/id_ed25519"], &["password"]);
        let msg = error_message(&e, "pve1");
        assert!(
            msg.contains("pve1 does not accept key login (it allows: password)"),
            "{msg}"
        );
        assert!(!msg.contains("ssh-copy-id"), "{msg}");
    }

    #[test]
    fn auth_failed_with_encrypted_key_suggests_ssh_add() {
        let e = auth_failed(
            &["/Users/me/.ssh/id_ed25519 (encrypted, skipped)"],
            &["publickey"],
        );
        let msg = error_message(&e, "pve1");
        assert!(msg.contains("ssh-add /Users/me/.ssh/id_ed25519"), "{msg}");
    }

    #[test]
    fn timeout_is_friendly() {
        let e = SshError::Protocol(TIMED_OUT.into());
        assert_eq!(error_message(&e, "pve1"), "Timed out connecting to pve1");
    }

    #[test]
    fn other_variants_name_the_host() {
        let io = SshError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "Connection refused",
        ));
        assert_eq!(
            error_message(&io, "pve1"),
            "Could not connect to pve1: Connection refused"
        );
        let proto = SshError::Protocol("kex failed".into());
        assert_eq!(
            error_message(&proto, "pve1"),
            "Could not connect to pve1: kex failed"
        );
        let config = SshError::Config("bad port".into());
        assert_eq!(
            error_message(&config, "pve1"),
            "SSH config error for pve1: bad port"
        );
    }

    /// A known_hosts over a temp dir and a connector that only counts its
    /// calls and fails: nothing here reaches the network or `~/.ssh`.
    fn fake_env(
        dir: &tempfile::TempDir,
        contents: &str,
    ) -> (SshEnv, PathBuf, Arc<std::sync::atomic::AtomicUsize>) {
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, contents).unwrap();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        let connector: Connector = Arc::new(move |_, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(SshError::Protocol("fake connector".into())) })
        });
        (SshEnv::new(path.clone(), None, connector), path, calls)
    }

    const OLD_LINE: &str = "# keep me\npve1 ssh-ed25519 \
        AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6\n\
        other ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6\n";

    fn block_on<T>(work: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(work)
    }

    #[test]
    fn replace_and_connect_rewrites_only_this_host_then_connects() {
        let dir = tempfile::tempdir().unwrap();
        let (env, path, calls) = fake_env(&dir, OLD_LINE);
        let spec = env.resolve("pve1").unwrap();
        let old_key = PublicKey::from_openssh(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICU6C8ZV+/jYFUTdXVoG7KBf4RB5jzH0apaw52DN3wC6",
        )
        .unwrap();
        let old = xorp_ssh::fingerprint(&old_key);
        let result = block_on(replace_and_connect(env, spec, old, test_key()));
        assert!(
            matches!(&result, Err(SshError::Protocol(m)) if m == "fake connector"),
            "connects after the write"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        let text = std::fs::read_to_string(&path).unwrap();
        let new = test_key().to_openssh().unwrap();
        assert!(
            text.starts_with("# keep me\nother ssh-ed25519 "),
            "{text:?}"
        );
        assert!(text.ends_with(&format!("pve1 {new}\n")), "{text:?}");
    }

    #[test]
    fn replace_against_a_stale_fingerprint_writes_nothing_and_asks_again() {
        let dir = tempfile::tempdir().unwrap();
        let (env, path, calls) = fake_env(&dir, OLD_LINE);
        let spec = env.resolve("pve1").unwrap();
        let result = block_on(replace_and_connect(env, spec, FP.into(), test_key()));
        match OpenFailure::from_error(result.err().expect("refused"), "pve1") {
            OpenFailure::NeedsReplace { old, .. } => assert_ne!(old, FP),
            other => panic!("expected the prompt again, got {other:?}"),
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD_LINE);
    }
}
