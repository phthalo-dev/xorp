//! Errors for the SSH layer.

#[derive(Debug, thiserror::Error)]
pub enum SshError {
    /// `key` is the presented key, so the caller can pass it to
    /// `trust_host_key` once the user has accepted it.
    #[error("unknown host key {fingerprint}")]
    UnknownHostKey {
        fingerprint: String,
        key: Box<russh::keys::PublicKey>,
    },
    #[error(
        "host key changed (line {line}): known {known_fingerprint}, presented {presented_fingerprint}"
    )]
    HostKeyChanged {
        known_fingerprint: String,
        presented_fingerprint: String,
        line: usize,
    },
    #[error("host key {fingerprint} is revoked (line {line})")]
    HostKeyRevoked { fingerprint: String, line: usize },
    #[error("authentication failed (tried: {})", tried.join(", "))]
    AuthFailed { tried: Vec<String> },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("config error: {0}")]
    Config(String),
}

impl From<russh::Error> for SshError {
    fn from(e: russh::Error) -> Self {
        match e {
            russh::Error::IO(e) => SshError::Io(e),
            e => SshError::Protocol(e.to_string()),
        }
    }
}
