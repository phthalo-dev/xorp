//! Proxmox VE API client, models, JSON parsing and TLS trust (GPUI-free).
pub mod client;
pub mod error;
pub mod model;
pub mod tls;
pub mod upid;

pub use client::{ApiClient, Endpoint, PowerAction, Secret};
pub use error::ApiError;
pub use model::*;
pub use upid::Upid;
