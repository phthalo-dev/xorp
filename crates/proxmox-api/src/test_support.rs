//! Test-only PKI and TLS server: an rcgen CA, leaf certificates, and a
//! tokio-rustls server on 127.0.0.1 with an ephemeral port. Nothing here
//! talks to any host other than the local loopback listener. Behind the
//! `test-util` feature, so other crates' tests can use the canned server.

use std::net::SocketAddr;
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig, SupportedProtocolVersion};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// A certificate plus the PKCS#8 DER of its private key.
pub struct Leaf {
    pub cert: CertificateDer<'static>,
    pub key: Vec<u8>,
}

impl Leaf {
    pub fn key_der(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.clone()).into()
    }
}

pub struct TestCa {
    pub cert: CertificateDer<'static>,
    issuer: Issuer<'static, KeyPair>,
}

impl Default for TestCa {
    fn default() -> Self {
        Self::new()
    }
}

impl TestCa {
    pub fn new() -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Xorp Test CA");
        let key = KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap().der().clone();
        Self {
            cert,
            issuer: Issuer::new(params, key),
        }
    }

    /// A leaf for `names` signed by this CA.
    pub fn leaf(&self, names: &[&str]) -> Leaf {
        self.sign(leaf_params(names))
    }

    /// A leaf for `names` signed by this CA whose validity ended in 2001.
    pub fn expired_leaf(&self, names: &[&str]) -> Leaf {
        let mut params = leaf_params(names);
        params.not_before = rcgen::date_time_ymd(2000, 1, 1);
        params.not_after = rcgen::date_time_ymd(2001, 1, 1);
        self.sign(params)
    }

    fn sign(&self, params: CertificateParams) -> Leaf {
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &self.issuer).unwrap().der().clone();
        Leaf {
            cert,
            key: key.serialize_der(),
        }
    }

    /// A webpki verifier whose only root is this CA (the test "system").
    pub fn base_verifier(&self) -> Arc<dyn rustls::client::danger::ServerCertVerifier> {
        let mut roots = RootCertStore::empty();
        roots.add(self.cert.clone()).unwrap();
        rustls::client::WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider())
            .build()
            .unwrap()
    }
}

fn leaf_params(names: &[&str]) -> CertificateParams {
    let mut params =
        CertificateParams::new(names.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
    params.distinguished_name.push(
        rcgen::DnType::CommonName,
        names.first().copied().unwrap_or("leaf"),
    );
    params
}

/// A self-signed leaf for `names`.
pub fn self_signed(names: &[&str]) -> Leaf {
    let params = leaf_params(names);
    let key = KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap().der().clone();
    Leaf {
        cert,
        key: key.serialize_der(),
    }
}

/// A fresh private key that matches no certificate built here.
pub fn unrelated_key() -> Vec<u8> {
    KeyPair::generate().unwrap().serialize_der()
}

/// Serves exactly the given certificate and signs with exactly the given key,
/// with no check that the two belong together.
#[derive(Debug)]
struct FixedResolver(Arc<CertifiedKey>);

impl ResolvesServerCert for FixedResolver {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

pub struct Server {
    pub addr: SocketAddr,
}

/// Serves `cert` but signs the handshake with `signing_key` (PKCS#8 DER),
/// limited to `versions`. When the key belongs to the certificate this is
/// an ordinary server; otherwise it is an impostor that holds a copy of the
/// certificate but not its key.
pub async fn serve_with(
    cert: CertificateDer<'static>,
    signing_key: Vec<u8>,
    versions: &[&'static SupportedProtocolVersion],
) -> Server {
    let provider = provider();
    let key = provider
        .key_provider
        .load_private_key(PrivatePkcs8KeyDer::from(signing_key).into())
        .unwrap();
    let certified = Arc::new(CertifiedKey::new(vec![cert], key));
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(FixedResolver(certified)));
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    let _ = tls.write_all(b"hello").await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    Server { addr }
}

/// An ordinary server presenting `leaf` (TLS 1.2 and 1.3).
pub async fn serve(leaf: &Leaf) -> Server {
    serve_with(leaf.cert.clone(), leaf.key.clone(), rustls::ALL_VERSIONS).await
}

/// Connects to `server` as `name` and reads the greeting. `Ok` only when the
/// handshake completed and application data arrived.
pub async fn handshake(
    config: ClientConfig,
    server: &Server,
    name: &str,
) -> Result<(), std::io::Error> {
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tcp = TcpStream::connect(server.addr).await?;
    let name = ServerName::try_from(name.to_string()).unwrap();
    let mut tls = connector.connect(name, tcp).await?;
    let mut buf = Vec::new();
    tls.read_to_end(&mut buf).await?;
    assert_eq!(buf, b"hello");
    Ok(())
}

// ---- canned HTTP/1.1 over TLS ----------------------------------------------

/// One request as the test server read it.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    /// Path and query, exactly as sent on the request line.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    /// The first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// What the server does with a request.
pub enum Reply {
    /// Write these bytes verbatim, then close.
    Raw(Vec<u8>),
    /// Read the request and never answer.
    Hang,
}

/// `HTTP/1.1 {status_line}` with a JSON body. `status_line` is the code and
/// reason phrase, e.g. `200 OK` or `403 Permission check failed (…)`.
pub fn reply(status_line: &str, body: &str) -> Reply {
    Reply::Raw(
        format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json;charset=UTF-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
    )
}

pub fn ok(body: &str) -> Reply {
    reply("200 OK", body)
}

pub struct HttpServer {
    pub addr: SocketAddr,
    /// Every request read so far, in arrival order.
    pub requests: Arc<std::sync::Mutex<Vec<HttpRequest>>>,
    accept: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl HttpServer {
    /// Closes the listener: later connections to `addr` are refused.
    pub async fn stop(&self) {
        let task = self.accept.lock().unwrap().take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

/// A TLS server presenting `leaf` that answers each HTTP/1.1 request with
/// `handler(&request)`, one request per connection.
pub async fn serve_http<F>(leaf: &Leaf, handler: F) -> HttpServer
where
    F: Fn(&HttpRequest) -> Reply + Send + Sync + 'static,
{
    serve_http_on(0, leaf, handler).await
}

/// [`serve_http`] on local port `port` (0: any), e.g. a stopped server's,
/// so a client already pointed there meets another certificate.
pub async fn serve_http_on<F>(port: u16, leaf: &Leaf, handler: F) -> HttpServer
where
    F: Fn(&HttpRequest) -> Reply + Send + Sync + 'static,
{
    let provider = provider();
    let key = provider
        .key_provider
        .load_private_key(leaf.key_der())
        .unwrap();
    let certified = Arc::new(CertifiedKey::new(vec![leaf.cert.clone()], key));
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(FixedResolver(certified)));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let log = requests.clone();
    let accept = tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let handler = handler.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                let Some(request) = read_request(&mut tls).await else {
                    return;
                };
                log.lock().unwrap().push(request.clone());
                match handler(&request) {
                    Reply::Raw(bytes) => {
                        let _ = tls.write_all(&bytes).await;
                        let _ = tls.shutdown().await;
                    }
                    Reply::Hang => {
                        // Keep the connection open without answering.
                        std::future::pending::<()>().await;
                    }
                }
            });
        }
    });
    HttpServer {
        addr,
        requests,
        accept: std::sync::Mutex::new(Some(accept)),
    }
}

async fn read_request<S: tokio::io::AsyncRead + Unpin>(stream: &mut S) -> Option<HttpRequest> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8(buf[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
        .collect();
    let len: usize = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(HttpRequest {
        method,
        target,
        headers,
        body,
    })
}
