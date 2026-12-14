//! The Proxmox VE API client: token auth over HTTPS with [`crate::tls`]
//! certificate trust, and the calls Xorp makes.
//!
//! Each [`ApiClient`] owns one `reqwest::Client` built on its own rustls
//! `ClientConfig`. A trust change means building a new `ApiClient`: TLS
//! session resumption skips the certificate check, so a config (and its
//! session cache) must never outlive the trust it was built for.

use std::collections::BTreeMap;
use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use rustls::ClientConfig;
use rustls::client::Resumption;
use rustls::client::danger::ServerCertVerifier;

use crate::error::ApiError;
use crate::model::{
    ClusterStatus, ConfigApplied, ConfigEdit, Disk, GuestConfig, GuestInterface, GuestKind,
    GuestRrdRow, GuestStatus, NodeRrdRow, ParseError, PendingEntry, Resource, Snapshot,
    StorageRrdRow, StorageVolume, TaskStatus, TaskSummary, Timeframe, Version, ZfsPool,
    parse_agent_interfaces, parse_cluster_status, parse_cluster_tasks, parse_disks,
    parse_guest_config, parse_guest_pending, parse_guest_rrd, parse_guest_status,
    parse_lxc_interfaces, parse_node_rrd, parse_resources, parse_snapshots, parse_storage_content,
    parse_storage_rrd, parse_task_log, parse_task_status, parse_upid_response, parse_version,
    parse_zfs_pools,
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
    /// No connection pool and its own TLS config: see [`probe`](Self::probe).
    probe_http: reqwest::Client,
    host: String,
    base: Url,
    /// `PVEAPIToken=…`, marked sensitive.
    auth: HeaderValue,
    observer: TrustObserver,
    /// Records only the probe client's handshakes.
    probe_observer: TrustObserver,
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
    /// observer records what the handshakes of the ordinary calls presented
    /// (it is shared by concurrent calls, and a pooled call makes no
    /// handshake). To decide what trust to record, use
    /// [`probe`](Self::probe), which has its own record.
    pub fn new(
        endpoint: Endpoint,
        secret: Secret,
        trust: CertTrust,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        Self::build(endpoint, secret, || client_config(trust.clone()), TIMEOUT)
    }

    /// As [`new`](Self::new), over an explicit base verifier (tests use a
    /// webpki verifier over a test CA).
    pub fn with_base_verifier(
        endpoint: Endpoint,
        secret: Secret,
        trust: CertTrust,
        base: Arc<dyn ServerCertVerifier>,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        let make = || client_config_with_base(trust.clone(), base.clone());
        Self::build(endpoint, secret, make, TIMEOUT)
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
        let make = || client_config_with_base(trust.clone(), base.clone());
        Self::build(endpoint, secret, make, timeout)
    }

    fn build(
        endpoint: Endpoint,
        secret: Secret,
        make_config: impl Fn() -> Result<(ClientConfig, TrustObserver), rustls::Error>,
        timeout: Duration,
    ) -> Result<(ApiClient, TrustObserver), ApiError> {
        let host = endpoint.host.clone();
        let connect = |detail: &str| ApiError::Connect {
            host: host.clone(),
            detail: detail.to_string(),
        };

        let base = Url::parse(&endpoint.base_url())
            .ok()
            .filter(|url| url.path_segments().is_some() && names_endpoint(url, &endpoint))
            .ok_or_else(|| connect("invalid host name"))?;

        let mut token = format!("PVEAPIToken={}={}", endpoint.token_id, secret.expose());
        let auth = HeaderValue::from_str(&token);
        wipe(&mut token);
        drop(secret);
        let mut auth = auth
            .map_err(|_| connect("the token ID or secret contains characters HTTP can't carry"))?;
        auth.set_sensitive(true);

        let make = || {
            let (mut config, observer) = make_config()
                .map_err(|e| connect(&format!("couldn't set up certificate checking: {e}")))?;
            // reqwest sets no ALPN on a preconfigured config; offer only
            // what this build speaks (no HTTP/2).
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            // Every new connection runs the full certificate check, so the
            // observer always describes the handshake a connection made.
            config.resumption = Resumption::disabled();
            Ok::<_, ApiError>((config, observer))
        };
        let (config, observer) = make()?;
        // The probe gets its own config, verifier and observer, so no
        // other request's handshake can land in the probe's record.
        let (probe_config, probe_observer) = make()?;
        let builder = || {
            reqwest::Client::builder()
                .http1_only()
                .connect_timeout(timeout)
                .timeout(timeout)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
        };
        let http = builder()
            .tls_backend_preconfigured(config)
            .build()
            .map_err(|e| connect(&detail(&e)))?;
        // Never reuses a connection: each probe makes a fresh handshake.
        let probe_http = builder()
            .tls_backend_preconfigured(probe_config)
            .pool_max_idle_per_host(0)
            .build()
            .map_err(|e| connect(&detail(&e)))?;

        let client = ApiClient {
            http,
            probe_http,
            host,
            base,
            auth,
            observer: observer.clone(),
            probe_observer,
        };
        Ok((client, observer))
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// `GET /version`.
    pub async fn version(&self) -> Result<Version, ApiError> {
        let body = self.call(Method::GET, &["version"], &[]).await?;
        self.parse(parse_version(&body))
    }

    /// `GET /version` over a fresh connection (no pooled connection, no
    /// TLS resumption), then what that handshake's certificate check saw.
    /// On `Ok` the handshake and request succeeded, so `accepted_by_system`
    /// is meaningful and the trust can be persisted.
    ///
    /// The probe has its own TLS config and observer, separate from the
    /// other calls' (and from the observer [`new`](Self::new) returns):
    /// other calls on this client, concurrent or not, never touch its
    /// record. Run one probe at a time per client; two concurrent probes
    /// share that record.
    pub async fn probe(&self) -> Result<(Version, ObservedTrust), ApiError> {
        let body = self
            .call_with(
                &self.probe_http,
                &self.probe_observer,
                Method::GET,
                &["version"],
                &[],
            )
            .await?;
        let version = self.parse(parse_version(&body))?;
        Ok((version, self.probe_observer.snapshot()))
    }

    /// What the last probe's handshake recorded. Test-only.
    #[cfg(feature = "test-util")]
    pub fn probe_record(&self) -> ObservedTrust {
        self.probe_observer.snapshot()
    }

    /// `GET /cluster/resources`.
    pub async fn cluster_resources(&self) -> Result<Vec<Resource>, ApiError> {
        let body = self
            .call(Method::GET, &["cluster", "resources"], &[])
            .await?;
        self.parse(parse_resources(&body))
    }

    /// `GET /cluster/status`.
    pub async fn cluster_status(&self) -> Result<ClusterStatus, ApiError> {
        let body = self.call(Method::GET, &["cluster", "status"], &[]).await?;
        self.parse(parse_cluster_status(&body))
    }

    /// `GET /cluster/tasks`.
    pub async fn cluster_tasks(&self) -> Result<Vec<TaskSummary>, ApiError> {
        let body = self.call(Method::GET, &["cluster", "tasks"], &[]).await?;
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
        let body = self.call(Method::POST, &path, &[]).await?;
        self.parse(parse_upid_response(&body))
    }

    /// `GET /nodes/{node}/tasks/{upid}/status`.
    pub async fn task_status(&self, node: &str, upid: &Upid) -> Result<TaskStatus, ApiError> {
        let path = ["nodes", node, "tasks", &upid.0, "status"];
        let body = self.call(Method::GET, &path, &[]).await?;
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
        let body = self.call(Method::GET, &path, &[("limit", &limit)]).await?;
        self.parse(parse_task_log(&body))
    }

    /// `GET /nodes/{node}/{qemu|lxc}/{vmid}/status/current`.
    pub async fn guest_status(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<GuestStatus, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "status", "current"];
        let body = self.call(Method::GET, &path, &[]).await?;
        self.parse(parse_guest_status(&body))
    }

    /// The guest's live addresses: QEMU through the guest agent
    /// (`agent/network-get-interfaces`), LXC through `interfaces`.
    pub async fn guest_interfaces(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<Vec<GuestInterface>, ApiError> {
        let vmid = vmid.to_string();
        let base = ["nodes", node, kind.path(), &vmid];
        match kind {
            GuestKind::Qemu => {
                let path = [
                    base[0],
                    base[1],
                    base[2],
                    base[3],
                    "agent",
                    "network-get-interfaces",
                ];
                let body = self.call(Method::GET, &path, &[]).await?;
                self.parse(parse_agent_interfaces(&body))
            }
            GuestKind::Lxc => {
                let path = [base[0], base[1], base[2], base[3], "interfaces"];
                let body = self.call(Method::GET, &path, &[]).await?;
                self.parse(parse_lxc_interfaces(&body))
            }
        }
    }

    /// `GET /nodes/{node}/{qemu|lxc}/{vmid}/config`.
    pub async fn guest_config(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<GuestConfig, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "config"];
        let body = self.call(Method::GET, &path, &[]).await?;
        self.parse(parse_guest_config(&body))
    }

    /// `GET /nodes/{node}/{qemu|lxc}/{vmid}/pending`.
    pub async fn guest_pending(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<Vec<PendingEntry>, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "pending"];
        let body = self.call(Method::GET, &path, &[]).await?;
        self.parse(parse_guest_pending(&body))
    }

    /// Applies a config edit, form-encoded: `POST config` for QEMU (answers
    /// with a task), `PUT config` for LXC (applied at once).
    pub async fn set_guest_config(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        edit: &ConfigEdit,
    ) -> Result<ConfigApplied, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "config"];
        let delete = edit.delete.join(",");
        let mut form: Vec<(&str, &str)> = vec![("digest", &edit.digest)];
        form.extend(edit.set.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        if !delete.is_empty() {
            form.push(("delete", &delete));
        }
        match kind {
            GuestKind::Qemu => {
                let body = self.call_form(Method::POST, &path, &form).await?;
                Ok(ConfigApplied::Task(self.parse(parse_upid_response(&body))?))
            }
            GuestKind::Lxc => {
                self.call_form(Method::PUT, &path, &form).await?;
                Ok(ConfigApplied::Done)
            }
        }
    }

    /// `GET /nodes/{node}/{qemu|lxc}/{vmid}/snapshot`: the snapshots and
    /// the parent of the `current` marker (what the guest runs on).
    pub async fn snapshots(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
    ) -> Result<(Vec<Snapshot>, Option<String>), ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "snapshot"];
        let body = self.call(Method::GET, &path, &[]).await?;
        self.parse(parse_snapshots(&body))
    }

    /// `POST .../snapshot`. `vmstate` (RAM) is sent only for QEMU.
    pub async fn create_snapshot(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        name: &str,
        description: &str,
        vmstate: bool,
    ) -> Result<Upid, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "snapshot"];
        let mut form = vec![("snapname", name)];
        if !description.is_empty() {
            form.push(("description", description));
        }
        if vmstate && kind == GuestKind::Qemu {
            form.push(("vmstate", "1"));
        }
        let body = self.call_form(Method::POST, &path, &form).await?;
        self.parse(parse_upid_response(&body))
    }

    /// `POST .../snapshot/{name}/rollback`.
    pub async fn rollback_snapshot(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        name: &str,
    ) -> Result<Upid, ApiError> {
        let vmid = vmid.to_string();
        let path = [
            "nodes",
            node,
            kind.path(),
            &vmid,
            "snapshot",
            name,
            "rollback",
        ];
        let body = self.call(Method::POST, &path, &[]).await?;
        self.parse(parse_upid_response(&body))
    }

    /// `DELETE .../snapshot/{name}`.
    pub async fn delete_snapshot(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        name: &str,
    ) -> Result<Upid, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "snapshot", name];
        let body = self.call(Method::DELETE, &path, &[]).await?;
        self.parse(parse_upid_response(&body))
    }

    /// `GET /nodes/{node}/rrddata`.
    pub async fn node_rrd(&self, node: &str, tf: Timeframe) -> Result<Vec<NodeRrdRow>, ApiError> {
        let body = self
            .call(Method::GET, &["nodes", node, "rrddata"], &rrd_query(tf))
            .await?;
        self.parse(parse_node_rrd(&body))
    }

    /// `GET /nodes/{node}/storage/{storage}/rrddata`.
    pub async fn storage_rrd(
        &self,
        node: &str,
        storage: &str,
        tf: Timeframe,
    ) -> Result<Vec<StorageRrdRow>, ApiError> {
        let path = ["nodes", node, "storage", storage, "rrddata"];
        let body = self.call(Method::GET, &path, &rrd_query(tf)).await?;
        self.parse(parse_storage_rrd(&body))
    }

    /// `GET /nodes/{node}/{qemu|lxc}/{vmid}/rrddata`.
    pub async fn guest_rrd(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        tf: Timeframe,
    ) -> Result<Vec<GuestRrdRow>, ApiError> {
        let vmid = vmid.to_string();
        let path = ["nodes", node, kind.path(), &vmid, "rrddata"];
        let body = self.call(Method::GET, &path, &rrd_query(tf)).await?;
        self.parse(parse_guest_rrd(&body))
    }

    /// `GET /nodes/{node}/storage/{storage}/content`.
    pub async fn storage_content(
        &self,
        node: &str,
        storage: &str,
    ) -> Result<Vec<StorageVolume>, ApiError> {
        let path = ["nodes", node, "storage", storage, "content"];
        let body = self.call(Method::GET, &path, &[]).await?;
        self.parse(parse_storage_content(&body))
    }

    /// `GET /nodes/{node}/disks/zfs`.
    pub async fn node_zfs(&self, node: &str) -> Result<Vec<ZfsPool>, ApiError> {
        let body = self
            .call(Method::GET, &["nodes", node, "disks", "zfs"], &[])
            .await?;
        self.parse(parse_zfs_pools(&body))
    }

    /// `GET /nodes/{node}/disks/list`.
    pub async fn node_disks(&self, node: &str) -> Result<Vec<Disk>, ApiError> {
        let body = self
            .call(Method::GET, &["nodes", node, "disks", "list"], &[])
            .await?;
        self.parse(parse_disks(&body))
    }

    /// `GET /nodes/{node}/tasks?since={since}&limit=500`: every task, not
    /// only failures, so a later successful run can clear an older failure.
    pub async fn node_tasks(&self, node: &str, since: i64) -> Result<Vec<TaskSummary>, ApiError> {
        let since = since.to_string();
        let query = [("since", since.as_str()), ("limit", "500")];
        let body = self
            .call(Method::GET, &["nodes", node, "tasks"], &query)
            .await?;
        self.parse(parse_cluster_tasks(&body))
    }

    fn url(&self, path: &[&str], query: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("base URL checked in build")
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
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
        query: &[(&str, &str)],
    ) -> Result<String, ApiError> {
        self.call_with(&self.http, &self.observer, method, path, query)
            .await
    }

    /// As [`call`](Self::call) with a form-encoded body.
    async fn call_form(
        &self,
        method: Method,
        path: &[&str],
        form: &[(&str, &str)],
    ) -> Result<String, ApiError> {
        // Built with the `url` form serializer, so no reqwest feature is needed.
        let mut encoder = Url::parse("http://form.invalid/").expect("constant URL");
        encoder.query_pairs_mut().extend_pairs(form);
        let body = encoder.query().unwrap_or_default().to_string();
        let request = self
            .http
            .request(method, self.url(path, &[]))
            .header(AUTHORIZATION, self.auth.clone())
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        self.send(request, &self.observer).await
    }

    async fn call_with(
        &self,
        http: &reqwest::Client,
        observer: &TrustObserver,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<String, ApiError> {
        let request = http
            .request(method, self.url(path, query))
            .header(AUTHORIZATION, self.auth.clone());
        self.send(request, observer).await
    }

    async fn send(
        &self,
        request: RequestBuilder,
        observer: &TrustObserver,
    ) -> Result<String, ApiError> {
        let response = request
            .send()
            .await
            .map_err(|e| self.request_error(e, observer))?;
        let status = response.status();
        let phrase = response
            .extensions()
            .get::<hyper::ext::ReasonPhrase>()
            .map(|p| String::from_utf8_lossy(p.as_bytes()).trim().to_string())
            .filter(|p| !p.is_empty());

        if status.is_success() {
            return response
                .text()
                .await
                .map_err(|e| self.request_error(e, observer));
        }

        let host = self.host.clone();
        match status {
            StatusCode::UNAUTHORIZED => Err(ApiError::Unauthorized { host }),
            _ => {
                // Proxmox puts its error text in the reason phrase; fall back
                // to the body, then to the standard phrase. A 400 body is
                // always read, for its per-field errors.
                let body = if phrase.is_none() || status == StatusCode::BAD_REQUEST {
                    response.text().await.unwrap_or_default()
                } else {
                    String::new()
                };
                let reason = match phrase {
                    Some(phrase) => phrase,
                    None => body_reason(&body)
                        .or_else(|| status.canonical_reason().map(str::to_string))
                        .unwrap_or_default(),
                };
                if status == StatusCode::FORBIDDEN {
                    Err(ApiError::Forbidden { host, reason })
                } else if let Some(fields) = field_errors(status, &body) {
                    Err(ApiError::Invalid {
                        host,
                        reason,
                        fields,
                    })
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

    /// Maps a transport failure. It is a certificate error only when this
    /// request's own error chain shows rustls refusing the certificate; the
    /// observer, the single source of [`crate::tls::CertProblem`], then
    /// supplies the details. An older refusal still in the observer never
    /// turns a later refused connection or reset into `Cert`.
    fn request_error(&self, err: reqwest::Error, observer: &TrustObserver) -> ApiError {
        let host = self.host.clone();
        if err.is_timeout() {
            return ApiError::Timeout { host };
        }
        if certificate_refused(&err)
            && let Some(problem) = observer.snapshot().problem
        {
            return ApiError::Cert { host, problem };
        }
        ApiError::Connect {
            host,
            detail: detail(&err),
        }
    }
}

/// True when `err`'s chain holds a `rustls::Error::InvalidCertificate`.
/// `io::Error::source()` skips its custom payload, so each `io::Error` link's
/// payload is searched too (tokio-rustls wraps the rustls error there).
///
/// Matching `InvalidCertificate` alone is enough: on macOS,
/// rustls-platform-verifier 0.7 (`src/verification/apple.rs`,
/// `verify_certificate`) maps every trust-evaluation failure to it, the
/// known codes to specific `CertificateError`s (host name mismatch →
/// `NotValidForName`, no chain → `UnknownIssuer`, revoked, bad EKU) and
/// every other one, untrusted, self-signed and expired included, to
/// `InvalidCertificate(Other(..))` through `invalid_certificate`. Our own
/// `TrustVerifier` refuses with `InvalidCertificate` too. Its other errors
/// (`General`, `Other`, `FailedToGetCurrentTime`) are setup failures, not
/// a refused certificate.
fn certificate_refused(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut next = Some(err);
    while let Some(link) = next {
        if let Some(rustls::Error::InvalidCertificate(_)) = link.downcast_ref::<rustls::Error>() {
            return true;
        }
        if let Some(payload) = link
            .downcast_ref::<std::io::Error>()
            .and_then(|io| io.get_ref())
            && certificate_refused(payload)
        {
            return true;
        }
        next = link.source();
    }
    false
}

/// The URL parser accepted the base URL as naming exactly the endpoint's
/// host and port (rejects e.g. `pve/x` or `user@pve`).
fn names_endpoint(url: &Url, endpoint: &Endpoint) -> bool {
    let unbracket = |h: &str| -> String {
        h.strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(h)
            .to_ascii_lowercase()
    };
    let (Some(parsed), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    let (parsed, wanted) = (unbracket(parsed), unbracket(&endpoint.host));
    let same_host = match (parsed.parse::<Ipv6Addr>(), wanted.parse::<Ipv6Addr>()) {
        (Ok(a), Ok(b)) => a == b,
        _ => parsed == wanted,
    };
    same_host && port == endpoint.port && url.username().is_empty() && url.password().is_none()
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

/// The per-field `errors` of a 400 body, if it has any.
fn field_errors(status: StatusCode, body: &str) -> Option<BTreeMap<String, String>> {
    if status != StatusCode::BAD_REQUEST {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let fields: BTreeMap<String, String> = value
        .get("errors")?
        .as_object()?
        .iter()
        .map(|(field, text)| {
            let text = text
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| text.to_string());
            (field.clone(), text.trim().to_string())
        })
        .collect();
    (!fields.is_empty()).then_some(fields)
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

fn rrd_query(tf: Timeframe) -> [(&'static str, &'static str); 2] {
    [("timeframe", tf.as_str()), ("cf", "AVERAGE")]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config that can't be built (the platform verifier failing) is a
    /// connect error, never a panic.
    #[test]
    fn a_config_failure_is_a_connect_error() {
        let endpoint = Endpoint {
            host: "pve.invalid".into(),
            port: 8006,
            token_id: "root@pam!xorp".into(),
        };
        let failed = ApiClient::build(
            endpoint,
            Secret::new("s3cret"),
            || Err(rustls::Error::General("no platform verifier".into())),
            TIMEOUT,
        );
        match failed {
            Err(ApiError::Connect { host, detail }) => {
                assert_eq!(host, "pve.invalid");
                assert!(detail.contains("no platform verifier"), "{detail}");
                assert!(!detail.contains("s3cret"));
            }
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("built a client without a config"),
        }
    }
}
