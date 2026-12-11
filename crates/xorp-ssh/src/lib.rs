//! SSH support for Xorp: host resolution, known_hosts, (later) the russh client.

pub mod error;
pub mod host;
pub mod known_hosts;

pub use error::SshError;
pub use host::{HostSpec, resolve_host};
pub use known_hosts::{HostKeyStatus, check_host_key, fingerprint, trust_host_key};
