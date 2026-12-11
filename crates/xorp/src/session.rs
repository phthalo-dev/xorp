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
        SshError::AuthFailed { tried } => {
            let mut text = format!("Authentication failed for {host}.\n");
            if tried.is_empty() {
                text.push_str("No keys were tried (no agent identities or key files found).\n");
            } else {
                text.push_str("Tried:\n");
                for key in tried {
                    text.push_str(&format!("  • {key}\n"));
                }
            }
            text.push_str("Add your key to the agent: `ssh-add ~/.ssh/<key>`");
            text
        }
        SshError::Protocol(msg) if msg == TIMED_OUT => format!("Timed out connecting to {host}"),
        SshError::Protocol(msg) => format!("Could not connect to {host}: {msg}"),
        SshError::Io(err) => format!("Could not connect to {host}: {err}"),
        SshError::Config(msg) => format!("SSH config error for {host}: {msg}"),
    }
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

    #[test]
    fn auth_failed_lists_keys_and_hint() {
        let e = SshError::AuthFailed {
            tried: vec!["agent: me@mac".into(), "/Users/me/.ssh/id_ed25519".into()],
        };
        let msg = error_message(&e, "pve1");
        assert!(msg.contains("agent: me@mac"), "{msg}");
        assert!(msg.contains("/Users/me/.ssh/id_ed25519"), "{msg}");
        assert!(
            msg.ends_with("Add your key to the agent: `ssh-add ~/.ssh/<key>`"),
            "{msg}"
        );
    }

    #[test]
    fn auth_failed_with_nothing_tried_still_hints() {
        let msg = error_message(&SshError::AuthFailed { tried: vec![] }, "pve1");
        assert!(msg.contains("No keys were tried"), "{msg}");
        assert!(msg.contains("ssh-add"), "{msg}");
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
