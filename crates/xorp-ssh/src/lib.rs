//! SSH support for Xorp: host resolution, known_hosts, and the russh client.

pub mod channel;
pub mod connection;
pub mod error;
pub mod host;
pub mod known_hosts;

#[cfg(feature = "test-util")]
pub use channel::FakePty;
pub use channel::{ExecOutput, PtyChannel, PtyEvent};
pub use connection::{ConnectOptions, SshConnection};
pub use error::SshError;
pub use host::{AgentSource, HostSpec, parse_input, resolve_host};
pub use known_hosts::{
    HostKeyStatus, check_host_key, fingerprint, replace_host_key, trust_host_key,
};
/// The host key type carried by `SshError::UnknownHostKey` and `HostKeyChanged`.
pub use russh::keys::PublicKey;
