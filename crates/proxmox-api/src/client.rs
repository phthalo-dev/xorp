//! The Proxmox VE API client: token auth over HTTPS with [`crate::tls`]
//! certificate trust, and the calls Xorp makes.
//!
//! Each [`ApiClient`] owns one `reqwest::Client` built on its own rustls
//! `ClientConfig`. A trust change means building a new `ApiClient`: TLS
//! session resumption skips the certificate check, so a config (and its
//! session cache) must never outlive the trust it was built for.

use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use rustls::ClientConfig;
use rustls::client::danger::ServerCertVerifier;

use crate::error::ApiError;
use crate::model::{
    ClusterNode, GuestKind, ParseError, Resource, TaskStatus, TaskSummary, Version,
    parse_cluster_status, parse_cluster_tasks, parse_resources, parse_task_log, parse_task_status,
    parse_upid_response, parse_version,
};
use crate::tls::{CertTrust, ObservedTrust, TrustObserver, client_config, client_config_with_base};
use crate::upid::Upid;

/// Connect and whole-request timeout.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Where a Proxmox API lives and which token to use. Holds no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    /// `user@realm!tokenname`.
    pub token_id: String,
}

impl Endpoint {
    /// `https://{host}:{port}/api2/json`, with IPv6 literals bracketed.
    pub fn base_url(&self) -> String {
        let host = self.host.as_str();
        if host.parse::<Ipv6Addr>().is_ok() {
            format!("https://[{host}]:{}/api2/json", self.port)
        } else {
            format!("https://{host}:{}/api2/json", self.port)
        }
    }
}

/// An API token secret. Never printed: `Debug` shows `Secret(…)` and there
/// is no `Display`. The bytes are overwritten when it is dropped.
pub struct Secret(String);

impl Secret {
    pub fn new(secret: impl Into<String>) -> Secret {
        Secret(secret.into())
    }

    /// The secret itself, for the Authorization header and Keychain only.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Secret {
    fn from(secret: String) -> Secret {
        Secret(secret)
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Overwrites a string's bytes with zeros (best effort: copies made
/// elsewhere, such as the header value, are not reached).
fn wipe(s: &mut String) {
    let mut bytes = std::mem::take(s).into_bytes();
    bytes.iter_mut().for_each(|b| *b = 0);
    std::hint::black_box(&bytes);
}

/// A guest power action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PowerAction {
    Start,
    Shutdown,
    Stop,
    Reboot,
}

impl PowerAction {
    /// The API path segment under `status/`.
    pub fn path(self) -> &'static str {
        match self {
            PowerAction::Start => "start",
            PowerAction::Shutdown => "shutdown",
            PowerAction::Stop => "stop",
            PowerAction::Reboot => "reboot",
        }
    }
}

/// A client for one server, trust and token. Cheap to clone; clones share
/// the connection pool and the [`TrustObserver`].
#[derive(Clone)]
pub struct ApiClient {
    http: reqwest::Client,
    host: String,
    base: Url,
    /// `PVEAPIToken=…`, marked sensitive.
    auth: HeaderValue,
    observer: TrustObserver,
}

impl fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiClient")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl ApiClient {
    /// A client using the platform verifier for system trust. The returned
    /// observer records what each handshake presented: after a successful
    /// call, its snapshot says whether the system accepted the certificate
    /// (see [`probe`](Self::probe)).
    pub fn new(
        endpoint: Endpoint,
        secret: Secret,
        trust: CertTrust,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        let (config, observer) = client_config(trust);
        Self::build(endpoint, secret, config, observer, TIMEOUT)
    }

    /// As [`new`](Self::new), over an explicit base verifier (tests use a
    /// webpki verifier over a test CA).
    pub fn with_base_verifier(
        endpoint: Endpoint,
        secret: Secret,
        trust: CertTrust,
        base: Arc<dyn ServerCertVerifier>,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        let (config, observer) = client_config_with_base(trust, base);
        Self::build(endpoint, secret, config, observer, TIMEOUT)
    }

    /// As [`with_base_verifier`](Self::with_base_verifier) with a shorter
    /// timeout. Test-only.
    #[cfg(feature = "test-util")]
    pub fn with_base_verifier_and_timeout(
        endpoint: Endpoint,
        secret: Secret,
        trust: CertTrust,
        base: Arc<dyn ServerCertVerifier>,
        timeout: Duration,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        let (config, observer) = client_config_with_base(trust, base);
        Self::build(endpoint, secret, config, observer, timeout)
    }

    fn build(
        endpoint: Endpoint,
        secret: Secret,
        mut config: ClientConfig,
        observer: TrustObserver,
        timeout: Duration,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        let host = endpoint.host.clone();
        let connect = |detail: &str| ApiError::Connect {
            host: host.clone(),
            detail: detail.to_string(),
        };

        let base = Url::parse(&endpoint.base_url())
            .ok()
            .filter(|url| url.path_segments().is_some())
            .ok_or_else(|| connect("the address isn't a valid host name"))?;

        let mut token = format!("PVEAPIToken={}={}", endpoint.token_id, secret.expose());
        let auth = HeaderValue::from_str(&token);
        wipe(&mut token);
        drop(secret);
        let mut auth = auth
            .map_err(|_| connect("the token ID or secret contains characters HTTP can't carry"))?;
        auth.set_sensitive(true);

        // reqwest sets no ALPN on a preconfigured config; offer only what
        // this build speaks (no HTTP/2).
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(config)
            .http1_only()
            .connect_timeout(timeout)
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|e| connect(&detail(&e)))?;

        let client = ApiClient {
            http,
            host,
            base,
            auth,
            observer: observer.clone(),
        };
        Ok((client, observer))
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// `GET /version`.
    pub async fn version(&self) -> Result<Version, ApiError> {
        let body = self.call(Method::GET, &["version"], None).await?;
        self.parse(parse_version(&body))
    }

    /// [`version`](Self::version), then what the handshake's certificate
    /// check saw. On `Ok` the connection succeeded, so `accepted_by_system`
    /// is meaningful and the trust can be persisted.
    pub async fn probe(&self) -> Result<(Version, ObservedTrust), ApiError> {
        let version = self.version().await?;
        Ok((version, self.observer.snapshot()))
    }

    /// `GET /cluster/resources`.
    pub async fn cluster_resources(&self) -> Result<Vec<Resource>, ApiError> {
        let body = self
            .call(Method::GET, &["cluster", "resources"], None)
            .await?;
        self.parse(parse_resources(&body))
    }

    /// `GET /cluster/status`.
    pub async fn cluster_status(&self) -> Result<Vec<ClusterNode>, ApiError> {
        let body = self.call(Method::GET, &["cluster", "status"], None).await?;
        self.parse(parse_cluster_status(&body))
    }

    /// `GET /cluster/tasks`.
    pub async fn cluster_tasks(&self) -> Result<Vec<TaskSummary>, ApiError> {
        let body = self.call(Method::GET, &["cluster", "tasks"], None).await?;
        self.parse(parse_cluster_tasks(&body))
    }

    /// `POST /nodes/{node}/{qemu|lxc}/{vmid}/status/{action}`.
    pub async fn power(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        action: PowerAction,
    ) -> Result<Upid, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "status", action.path()];
        let body = self.call(Method::POST, &path, None).await?;
        self.parse(parse_upid_response(&body))
    }

    /// `GET /nodes/{node}/tasks/{upid}/status`.
    pub async fn task_status(&self, node: &str, upid: &Upid) -> Result<TaskStatus, ApiError> {
        let path = ["nodes", node, "tasks", &upid.0, "status"];
        let body = self.call(Method::GET, &path, None).await?;
        self.parse(parse_task_status(&body))
    }

    /// `GET /nodes/{node}/tasks/{upid}/log?limit={limit}`.
    pub async fn task_log(
        &self,
        node: &str,
        upid: &Upid,
        limit: u32,
    ) -> Result<Vec<String>, ApiError> {
        let path = ["nodes", node, "tasks", &upid.0, "log"];
        let limit = limit.to_string();
        let body = self
            .call(Method::GET, &path, Some(("limit", &limit)))
            .await?;
        self.parse(parse_task_log(&body))
    }

    fn url(&self, path: &[&str], query: Option<(&str, &str)>) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("base URL checked in build")
            .extend(path);
        if let Some((key, value)) = query {
            url.query_pairs_mut().append_pair(key, value);
        }
        url
    }

    fn parse<T>(&self, parsed: Result<T, ParseError>) -> Result<T, ApiError> {
        parsed.map_err(|error| ApiError::Parse {
            host: self.host.clone(),
            error,
        })
    }

    /// Sends one request and returns the body of a success response.
    async fn call(
        &self,
        method: Method,
        path: &[&str],
        query: Option<(&str, &str)>,
    ) -> Result<String, ApiError> {
        let request = self
            .http
            .request(method, self.url(path, query))
            .header(AUTHORIZATION, self.auth.clone());
        self.send(request).await
    }

    async fn send(&self, request: RequestBuilder) -> Result<String, ApiError> {
        let response = request.send().await.map_err(|e| self.request_error(e))?;
        let status = response.status();
        let phrase = response
            .extensions()
            .get::<hyper::ext::ReasonPhrase>()
            .map(|p| String::from_utf8_lossy(p.as_bytes()).trim().to_string())
            .filter(|p| !p.is_empty());

        if status.is_success() {
            return response.text().await.map_err(|e| self.request_error(e));
        }

        let host = self.host.clone();
        match status {
            StatusCode::UNAUTHORIZED => Err(ApiError::Unauthorized { host }),
            _ => {
                // Proxmox puts its error text in the reason phrase; fall back
                // to the body, then to the standard phrase.
                let reason = match phrase {
                    Some(phrase) => phrase,
                    None => {
                        let body = response.text().await.unwrap_or_default();
                        body_reason(&body)
                            .or_else(|| status.canonical_reason().map(str::to_string))
                            .unwrap_or_default()
                    }
                };
                if status == StatusCode::FORBIDDEN {
                    Err(ApiError::Forbidden { host, reason })
                } else {
                    Err(ApiError::Http {
                        host,
                        status: status.as_u16(),
                        reason,
                    })
                }
            }
        }
    }

    /// Maps a transport failure. A refused certificate is read from the
    /// observer, the single source of [`crate::tls::CertProblem`].
    fn request_error(&self, err: reqwest::Error) -> ApiError {
        let host = self.host.clone();
        if err.is_timeout() {
            return ApiError::Timeout { host };
        }
        if let Some(problem) = self.observer.snapshot().problem {
            return ApiError::Cert { host, problem };
        }
        ApiError::Connect {
            host,
            detail: detail(&err),
        }
    }
}

/// The innermost cause's text (e.g. `Connection refused (os error 61)`),
/// which carries the useful detail without reqwest's URL wrapper.
fn detail(err: &(dyn std::error::Error + 'static)) -> String {
    let mut inner = err;
    while let Some(source) = inner.source() {
        inner = source;
    }
    inner.to_string()
}

/// Proxmox's error text from a JSON body: `message`, else the per-field
/// `errors` joined as `field: text`.
fn body_reason(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    if let Some(message) = value.get("message").and_then(|m| m.as_str()) {
        let message = message.trim();
        if !message.is_empty() {
            return Some(message.to_string());
        }
    }
    let errors = value.get("errors")?.as_object()?;
    let joined = errors
        .iter()
        .map(|(field, text)| {
            let text = text
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| text.to_string());
            format!("{field}: {}", text.trim())
        })
        .collect::<Vec<_>>()
        .join("; ");
    (!joined.is_empty()).then_some(joined)
}
