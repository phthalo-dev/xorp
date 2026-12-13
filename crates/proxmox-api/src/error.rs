//! Errors from the API client, with the exact text the UI shows.
use std::collections::BTreeMap;
use std::fmt;

use crate::model::ParseError;
use crate::tls::CertProblem;

/// A failed API call. Every variant names the host it was made to. No
/// variant ever holds the API token secret.
#[derive(Debug)]
pub enum ApiError {
    /// HTTP 401: the token ID or secret was rejected.
    Unauthorized { host: String },
    /// HTTP 403. `reason` is Proxmox's text, e.g.
    /// `Permission check failed (/vms/100, VM.PowerMgmt)`.
    Forbidden { host: String, reason: String },
    /// The certificate was refused (see [`crate::tls::TrustObserver`]).
    Cert { host: String, problem: CertProblem },
    /// No complete answer within the timeout (10 s).
    Timeout { host: String },
    /// The connection could not be made or broke before an answer.
    Connect { host: String, detail: String },
    /// Any other non-success status.
    Http {
        host: String,
        status: u16,
        reason: String,
    },
    /// HTTP 400 whose JSON body has per-field `errors`. `reason` is
    /// Proxmox's summary (e.g. `Parameter verification failed.`); `fields`
    /// maps a parameter name to what is wrong with it.
    Invalid {
        host: String,
        reason: String,
        fields: BTreeMap<String, String>,
    },
    /// A success status whose body could not be parsed.
    Parse { host: String, error: ParseError },
}

impl ApiError {
    pub fn host(&self) -> &str {
        match self {
            ApiError::Unauthorized { host }
            | ApiError::Forbidden { host, .. }
            | ApiError::Cert { host, .. }
            | ApiError::Timeout { host }
            | ApiError::Connect { host, .. }
            | ApiError::Http { host, .. }
            | ApiError::Invalid { host, .. }
            | ApiError::Parse { host, .. } => host,
        }
    }

    /// The text shown to the user (the plan's UI copy table).
    pub fn message(&self) -> String {
        match self {
            ApiError::Unauthorized { host } => {
                format!("Proxmox rejected the API token for {host}. Check the token ID and secret.")
            }
            ApiError::Forbidden { host, reason } => {
                format!("The API token can't do that on {host}: {reason}")
            }
            ApiError::Cert {
                host,
                problem: CertProblem::Untrusted { presented },
            } => format!(
                "{host} presented a certificate your Mac doesn't trust.\nSHA-256 {presented}"
            ),
            ApiError::Cert {
                host,
                problem:
                    CertProblem::Mismatch {
                        expected,
                        presented,
                    },
            } => format!(
                "The certificate for {host} changed. Expected {expected}, got {presented}. \
                 Xorp won't connect until you trust the new one from the server's menu."
            ),
            ApiError::Timeout { host } => format!("{host} didn't answer within 10 seconds."),
            ApiError::Connect { host, detail } => format!("Couldn't reach {host}: {detail}"),
            // Not in the copy table.
            ApiError::Http {
                host,
                status,
                reason,
            } => {
                if reason.is_empty() {
                    format!("{host} answered HTTP {status}.")
                } else {
                    format!("{host} answered HTTP {status}: {reason}")
                }
            }
            ApiError::Invalid { reason, .. } => reason.clone(),
            // Not in the copy table.
            ApiError::Parse { host, error } => {
                format!("Couldn't read the answer from {host}: {error}")
            }
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ApiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ApiError::Cert { problem, .. } => Some(problem),
            ApiError::Parse { error, .. } => Some(error),
            _ => None,
        }
    }
}
