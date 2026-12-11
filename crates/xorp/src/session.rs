//! Opening SSH sessions for the UI, and turning their errors into text.

use std::path::PathBuf;

use xorp_ssh::{HostSpec, PtyChannel, PublicKey, SshConnection, SshError, resolve_host};
use xorp_terminal::TermSize;

use crate::runtime;

/// `SshConnection::connect_with`'s timeout error.
const TIMED_OUT: &str = "connection timed out";

fn home() -> Result<PathBuf, SshError> {
    dirs::home_dir().ok_or_else(|| SshError::Config("no home directory".into()))
}

pub fn known_hosts_path() -> Result<PathBuf, SshError> {
    Ok(home()?.join(".ssh").join("known_hosts"))
}

/// Resolve `input` against `~/.ssh/config`.
pub fn resolve(input: &str) -> Result<HostSpec, SshError> {
    resolve_host(input, Some(&home()?.join(".ssh").join("config")))
}

async fn open(spec: HostSpec, size: TermSize) -> Result<PtyChannel, SshError> {
    let connection = SshConnection::connect(&spec, &known_hosts_path()?).await?;
    connection.open_pty(size, None).await
}

/// Connect and open a login shell PTY on the tokio runtime. Await the
/// result from a GPUI task.
pub fn spawn_open(
    spec: HostSpec,
    size: TermSize,
) -> impl Future<Output = Result<PtyChannel, SshError>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime::tokio().spawn(async move {
        let _ = tx.send(open(spec, size).await);
    });
    async move {
        rx.await
            .unwrap_or_else(|_| Err(SshError::Protocol("connection task stopped".into())))
    }
}

/// Why opening a session failed, as the UI acts on it.
#[derive(Debug, PartialEq, Eq)]
pub enum OpenFailure {
    /// The host key is not in known_hosts: ask, with exactly this key. Only
    /// `UnknownHostKey` lands here; a changed or revoked key never does.
    NeedsTrust {
        fingerprint: String,
        key: Box<PublicKey>,
    },
    /// Anything else, as text to show.
    Failed(String),
}

impl OpenFailure {
    pub fn from_error(e: SshError, host: &str) -> Self {
        match e {
            SshError::UnknownHostKey { fingerprint, key } => Self::NeedsTrust { fingerprint, key },
            e => Self::Failed(error_message(&e, host)),
        }
    }
}

/// Text for the connect screen and the disconnected banner. Never includes
/// key material: only fingerprints, file paths and agent key comments.
pub fn error_message(e: &SshError, host: &str) -> String {
    match e {
        SshError::UnknownHostKey { fingerprint, .. } => host_key_prompt_message(host, fingerprint),
        SshError::HostKeyChanged {
            known_fingerprint,
            presented_fingerprint,
            line,
        } => format!(
            "The host key for {host} has changed and does not match known_hosts line {line}.\n\
             Known key fingerprint: {known_fingerprint}\n\
             Presented key fingerprint: {presented_fingerprint}\n\
             If the change is expected, remove line {line} from ~/.ssh/known_hosts manually \
             and connect again."
        ),
        SshError::HostKeyRevoked { fingerprint, line } => format!(
            "The host key for {host} ({fingerprint}) is marked @revoked at known_hosts \
             line {line}. Refusing to connect."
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
            OpenFailure::Failed(msg) => panic!("expected a prompt, got {msg:?}"),
        }
    }

    #[test]
    fn changed_and_revoked_keys_never_reach_the_prompt() {
        let changed = SshError::HostKeyChanged {
            known_fingerprint: FP.into(),
            presented_fingerprint: OTHER.into(),
            line: 7,
        };
        let revoked = SshError::HostKeyRevoked {
            fingerprint: FP.into(),
            line: 3,
        };
        for e in [changed, revoked] {
            let expected = error_message(&e, "pve1");
            assert_eq!(
                OpenFailure::from_error(e, "pve1"),
                OpenFailure::Failed(expected)
            );
        }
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
    fn changed_names_both_fingerprints_and_line() {
        let e = SshError::HostKeyChanged {
            known_fingerprint: FP.into(),
            presented_fingerprint: OTHER.into(),
            line: 7,
        };
        let msg = error_message(&e, "pve1");
        assert!(msg.contains(FP) && msg.contains(OTHER), "{msg}");
        assert!(msg.contains("line 7"), "{msg}");
        assert!(msg.contains("remove line 7"), "{msg}");
        assert!(msg.contains("manually"), "{msg}");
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
}
