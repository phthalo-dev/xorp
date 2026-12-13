//! Proxmox VE API client, models, JSON parsing and TLS trust (GPUI-free).
pub mod client;
pub mod error;
pub mod model;
pub mod secrets;
#[cfg(feature = "test-util")]
pub mod test_support;
pub mod tls;
pub mod upid;

pub use client::{ApiClient, Endpoint, PowerAction, Secret};
pub use error::ApiError;
pub use model::*;
#[cfg(target_os = "macos")]
pub use secrets::KeychainSecrets;
pub use secrets::{KEYCHAIN_SERVICE, MemorySecrets, SecretError, SecretStore};
pub use upid::Upid;
