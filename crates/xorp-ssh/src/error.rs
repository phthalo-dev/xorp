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
    /// `key` is the presented key and `key_type` its algorithm
    /// (`ssh-ed25519`), so the caller can pass it to `replace_host_key` once
    /// the user has compared both fingerprints and accepted it.
    #[error(
        "host key changed (line {line}): known {known_fingerprint}, presented {presented_fingerprint}"
    )]
    HostKeyChanged {
        known_fingerprint: String,
        presented_fingerprint: String,
        line: usize,
        key: Box<russh::keys::PublicKey>,
        key_type: String,
    },
    /// The old key comes from a known_hosts line that `replace_host_key`
    /// will not rewrite: a wildcard or `!`-negated host pattern.
    #[error("known_hosts line {line} uses a host pattern and must be edited by hand")]
    HostKeyNotReplaceable { line: usize },
    #[error("host key {fingerprint} is revoked (line {line})")]
    HostKeyRevoked { fingerprint: String, line: usize },
    /// `server_methods` are the methods the server said it accepts after
    /// the last rejection (`publickey`, `password`, ...); empty if nothing
    /// was tried.
    #[error("authentication failed for {user} (tried: {})", tried.join(", "))]
    AuthFailed {
        user: String,
        port: u16,
        tried: Vec<String>,
        server_methods: Vec<String>,
    },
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
