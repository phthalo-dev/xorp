//! End-to-end tests against an in-process russh server on 127.0.0.1.
//!
//! Never touches the developer's SSH agent (`use_agent: false`).

use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, Pty};
use tokio::net::TcpListener;
use xorp_ssh::{
    AgentSource, ConnectOptions, HostSpec, PtyChannel, PtyEvent, SshConnection, SshError,
};
use xorp_terminal::TermSize;

const TIMEOUT: Duration = Duration::from_secs(10);
/// Hermetic: no agent, no `~/.ssh/id_*`; only the fixture's identity file.
const NO_AGENT: ConnectOptions = ConnectOptions {
    use_agent: false,
    use_default_identities: false,
    connect_timeout: TIMEOUT,
};

fn random_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

#[derive(Clone)]
struct TestServer {
    /// The only client key accepted; `None` rejects everything.
    accept: Option<PublicKey>,
    sizes: Arc<Mutex<Vec<(u32, u32)>>>,
    /// Session channels the client closed.
    closes: Arc<AtomicUsize>,
    /// PTY requests received.
    ptys: Arc<AtomicUsize>,
}

impl server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if self.accept.as_ref() == Some(key.public_key) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.ptys.fetch_add(1, Ordering::SeqCst);
        self.sizes.lock().unwrap().push((col_width, row_height));
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        match data {
            b"echo hi" => {
                session.data(channel, b"hi\n".to_vec())?;
                session.exit_status_request(channel, 0)?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            b"false" => {
                session.exit_status_request(channel, 1)?;
                session.eof(channel)?;
                session.close(channel)?;
            }
            // stderr, then stdout, then stays open.
            b"noisy" => {
                session.extended_data(channel, 1, b"oops\n".to_vec())?;
                session.data(channel, b"out\n".to_vec())?;
            }
            // Anything else (e.g. `cat`) stays open and echoes via `data`.
            _ => {}
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        _channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.sizes.lock().unwrap().push((col_width, row_height));
        Ok(())
    }

    async fn channel_close(
        &mut self,
        _channel: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.closes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if data == b"drop\r" {
            // Kill the whole session without closing the channel.
            return Err(russh::Error::Disconnect);
        }
        session.data(channel, data.to_vec())?;
        if data.windows(5).any(|w| w == b"exit\r") {
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
        }
        Ok(())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    host_key: PublicKey,
    known_hosts: PathBuf,
    identity: PathBuf,
    sizes: Arc<Mutex<Vec<(u32, u32)>>>,
    closes: Arc<AtomicUsize>,
    ptys: Arc<AtomicUsize>,
}

impl Fixture {
    fn spec(&self) -> HostSpec {
        HostSpec {
            alias: "loopback".into(),
            hostname: "127.0.0.1".into(),
            port: self.addr.port(),
            user: "tester".into(),
            identity_files: vec![self.identity.clone()],
            identity_agent: AgentSource::Env,
        }
    }

    fn known_hosts_line(&self, key: &PublicKey) -> String {
        format!(
            "[127.0.0.1]:{} {}\n",
            self.addr.port(),
            key.to_openssh().unwrap()
        )
    }

    fn trust(&self) {
        std::fs::write(&self.known_hosts, self.known_hosts_line(&self.host_key)).unwrap();
    }

    async fn connect(&self) -> Result<SshConnection, SshError> {
        tokio::time::timeout(
            TIMEOUT,
            SshConnection::connect_with(&self.spec(), &self.known_hosts, NO_AGENT),
        )
        .await
        .expect("connect timed out")
    }
}

/// Start a server; `accept_client` controls whether the identity is accepted.
async fn start(accept_client: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let host = random_key();
    let host_key = host.public_key().clone();
    let client = random_key();

    let identity = dir.path().join("id_test");
    let mut f = std::fs::File::create(&identity).unwrap();
    f.write_all(client.to_openssh(LineEnding::LF).unwrap().as_bytes())
        .unwrap();
    let known_hosts = dir.path().join("known_hosts");
    std::fs::write(&known_hosts, "").unwrap();

    let config = Arc::new(server::Config {
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        methods: russh::MethodSet::from(
            &[russh::MethodKind::PublicKey, russh::MethodKind::Password][..],
        ),
        keys: vec![host],
        ..Default::default()
    });
    let sizes = Arc::new(Mutex::new(Vec::new()));
    let closes = Arc::new(AtomicUsize::new(0));
    let ptys = Arc::new(AtomicUsize::new(0));
    let handler = TestServer {
        accept: accept_client.then(|| client.public_key().clone()),
        sizes: sizes.clone(),
        closes: closes.clone(),
        ptys: ptys.clone(),
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (config, handler) = (config.clone(), handler.clone());
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(config, stream, handler).await {
                    let _ = session.await;
                }
            });
        }
    });

    Fixture {
        _dir: dir,
        addr,
        host_key,
        known_hosts,
        identity,
        sizes,
        closes,
        ptys,
    }
}

fn size(cols: u16, rows: u16) -> TermSize {
    TermSize { cols, rows }
}

async fn open(fx: &Fixture) -> (SshConnection, PtyChannel) {
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    let pty = tokio::time::timeout(TIMEOUT, conn.open_pty(size(80, 24), None))
        .await
        .expect("open_pty timed out")
        .expect("open_pty");
    (conn, pty)
}

async fn next_event(pty: &PtyChannel) -> PtyEvent {
    tokio::time::timeout(TIMEOUT, pty.events.recv())
        .await
        .expect("event timed out")
        .expect("event channel closed")
}

#[tokio::test]
async fn loopback_unknown_host_errors() {
    let fx = start(true).await;
    match fx.connect().await {
        Err(SshError::UnknownHostKey { fingerprint, key }) => {
            assert_eq!(fingerprint, xorp_ssh::fingerprint(&fx.host_key));
            assert_eq!(*key, fx.host_key);
        }
        Err(e) => panic!("expected UnknownHostKey, got {e:?}"),
        Ok(_) => panic!("expected UnknownHostKey, got a connection"),
    }
}

#[tokio::test]
async fn loopback_trusting_presented_key_connects() {
    let fx = start(true).await;
    let key = match fx.connect().await {
        Err(SshError::UnknownHostKey { key, .. }) => key,
        Err(e) => panic!("expected UnknownHostKey, got {e:?}"),
        Ok(_) => panic!("expected UnknownHostKey, got a connection"),
    };
    xorp_ssh::trust_host_key(&fx.known_hosts, &fx.spec(), &key).expect("trust");
    fx.connect().await.expect("connect after trusting");
}

#[tokio::test]
async fn loopback_changed_host_errors() {
    let fx = start(true).await;
    let other = random_key().public_key().clone();
    std::fs::write(&fx.known_hosts, fx.known_hosts_line(&other)).unwrap();
    match fx.connect().await {
        Err(SshError::HostKeyChanged {
            known_fingerprint,
            presented_fingerprint,
            line,
            key,
            key_type,
        }) => {
            assert_eq!(*key, fx.host_key);
            assert_eq!(key_type, fx.host_key.algorithm().as_str());
            assert_eq!(known_fingerprint, xorp_ssh::fingerprint(&other));
            assert_eq!(presented_fingerprint, xorp_ssh::fingerprint(&fx.host_key));
            assert_eq!(line, 1);
        }
        Err(e) => panic!("expected HostKeyChanged, got {e:?}"),
        Ok(_) => panic!("expected HostKeyChanged, got a connection"),
    }
}

#[tokio::test]
async fn loopback_revoked_host_errors() {
    let fx = start(true).await;
    let line = format!("@revoked {}", fx.known_hosts_line(&fx.host_key));
    std::fs::write(&fx.known_hosts, line).unwrap();
    match fx.connect().await {
        Err(SshError::HostKeyRevoked { line, .. }) => assert_eq!(line, 1),
        Err(e) => panic!("expected HostKeyRevoked, got {e:?}"),
        Ok(_) => panic!("expected HostKeyRevoked, got a connection"),
    }
}

#[tokio::test]
async fn loopback_echo() {
    let fx = start(true).await;
    let (_conn, pty) = open(&fx).await;
    pty.write(b"hello xorp".to_vec());
    let mut got = Vec::new();
    while !got.windows(10).any(|w| w == b"hello xorp") {
        match next_event(&pty).await {
            PtyEvent::Data(d) => got.extend(d),
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[tokio::test]
async fn loopback_resize_reaches_server() {
    let fx = start(true).await;
    let (_conn, pty) = open(&fx).await;
    assert_eq!(fx.sizes.lock().unwrap().first(), Some(&(80, 24)));
    pty.resize(size(132, 43));
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while fx.sizes.lock().unwrap().last() != Some(&(132, 43)) {
        assert!(tokio::time::Instant::now() < deadline, "resize not seen");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn loopback_exit_reports_closed() {
    let fx = start(true).await;
    let (_conn, pty) = open(&fx).await;
    pty.write(b"exit\r".to_vec());
    loop {
        match next_event(&pty).await {
            PtyEvent::Data(_) => continue,
            PtyEvent::Closed {
                exit_status,
                reason,
            } => {
                assert_eq!(exit_status, Some(0));
                assert_eq!(reason, None);
                break;
            }
        }
    }
    // Writes and resizes after close are dropped, never panic.
    pty.write(b"late".to_vec());
    pty.resize(size(10, 10));
}

#[tokio::test]
async fn loopback_connection_lost_reports_closed() {
    let fx = start(true).await;
    let (_conn, pty) = open(&fx).await;
    pty.write(b"drop\r".to_vec());
    loop {
        if let PtyEvent::Closed {
            exit_status,
            reason,
        } = next_event(&pty).await
        {
            assert_eq!(exit_status, None);
            assert_eq!(reason.as_deref(), Some("connection lost"));
            break;
        }
    }
}

#[tokio::test]
async fn loopback_auth_failure_lists_tried() {
    let fx = start(false).await;
    fx.trust();
    match fx.connect().await {
        Err(SshError::AuthFailed {
            user,
            tried,
            server_methods,
            ..
        }) => {
            println!("tried: {tried:?}");
            let id = fx.identity.display().to_string();
            assert_eq!(tried, vec![id], "default identities must not be tried");
            assert_eq!(user, fx.spec().user);
            assert_eq!(server_methods, vec!["publickey", "password"]);
        }
        Err(e) => panic!("expected AuthFailed, got {e:?}"),
        Ok(_) => panic!("expected AuthFailed, got a connection"),
    }
}

#[tokio::test]
async fn loopback_encrypted_identity_is_skipped() {
    let fx = start(false).await;
    fx.trust();
    let enc = random_key()
        .encrypt(&mut rand::rng(), "secret")
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    let enc_path: &Path = &fx.identity.with_file_name("id_encrypted");
    std::fs::write(enc_path, enc.as_bytes()).unwrap();
    let mut spec = fx.spec();
    spec.identity_files = vec![enc_path.to_path_buf()];
    let result = tokio::time::timeout(
        TIMEOUT,
        SshConnection::connect_with(&spec, &fx.known_hosts, NO_AGENT),
    )
    .await
    .expect("connect timed out");
    match result {
        Err(SshError::AuthFailed { tried, .. }) => {
            let marker = format!("{} (encrypted, skipped)", enc_path.display());
            assert!(tried.contains(&marker), "{tried:?}");
        }
        Err(e) => panic!("expected AuthFailed, got {e:?}"),
        Ok(_) => panic!("expected AuthFailed, got a connection"),
    }
}

#[tokio::test]
async fn loopback_connect_times_out() {
    // Accepts TCP, never speaks SSH.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let spec = HostSpec {
        alias: "silent".into(),
        hostname: "127.0.0.1".into(),
        port,
        user: "tester".into(),
        identity_files: Vec::new(),
        identity_agent: AgentSource::Env,
    };
    let known_hosts = tempfile::NamedTempFile::new().unwrap();
    let opts = ConnectOptions {
        connect_timeout: Duration::from_secs(2),
        ..NO_AGENT
    };
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        TIMEOUT,
        SshConnection::connect_with(&spec, known_hosts.path(), opts),
    )
    .await
    .expect("connect_timeout was not honoured");
    match result {
        Err(SshError::Protocol(msg)) => assert_eq!(msg, "connection timed out"),
        Err(e) => panic!("expected timeout, got {e:?}"),
        Ok(_) => panic!("expected timeout, got a connection"),
    }
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn loopback_dropping_last_handle_closes_channel() {
    let fx = start(true).await;
    let (conn, pty) = open(&fx).await;
    let clone = pty.clone();
    drop(pty);
    assert_eq!(
        fx.closes.load(Ordering::SeqCst),
        0,
        "a clone is still alive"
    );
    drop(clone);
    // Keep the session itself up, so only the channel close can be observed.
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while fx.closes.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "channel never closed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(conn);
}

#[tokio::test]
async fn loopback_exec_captures_stdout_and_status() {
    let fx = start(true).await;
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    let out = conn.exec("echo hi").await.expect("exec");
    assert_eq!(out.stdout, b"hi\n");
    assert!(out.stderr.is_empty());
    assert_eq!(out.status, Some(0));
    assert_eq!(fx.ptys.load(Ordering::SeqCst), 0);
    assert!(!conn.is_closed());
}

#[tokio::test]
async fn loopback_exec_reports_failure_status() {
    let fx = start(true).await;
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    let out = conn.clone().exec("false").await.expect("exec");
    assert_eq!(out.status, Some(1));
    assert!(out.stdout.is_empty());
}

#[tokio::test]
async fn loopback_open_stream_requests_no_pty() {
    let fx = start(true).await;
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    let stream = conn.open_stream("cat").await.expect("open_stream");
    stream.resize(size(100, 30)); // no-op
    stream.write(b"ping\n".to_vec());
    assert_eq!(
        next_event(&stream).await,
        PtyEvent::Data(b"ping\n".to_vec())
    );
    assert_eq!(
        fx.ptys.load(Ordering::SeqCst),
        0,
        "no pty must be requested"
    );
    assert!(fx.sizes.lock().unwrap().is_empty(), "no window change sent");
}

#[tokio::test]
async fn loopback_stream_drops_stderr() {
    let fx = start(true).await;
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    // A control-mode stream: stderr must never reach the parser as data.
    let stream = conn.open_stream("noisy").await.expect("open_stream");
    assert_eq!(next_event(&stream).await, PtyEvent::Data(b"out\n".to_vec()));
}

#[tokio::test]
async fn loopback_exec_times_out_and_closes() {
    let fx = start(true).await;
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    let err = conn
        .exec_with_timeout("cat", Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, SshError::Protocol(m) if m == "command timed out"),
        "{err:?}"
    );
    wait_for_closes(&fx).await;
    drop(conn);
}

#[tokio::test]
async fn loopback_dropping_last_stream_closes_channel() {
    let fx = start(true).await;
    fx.trust();
    let conn = fx.connect().await.expect("connect");
    let stream = conn.open_stream("cat").await.expect("open_stream");
    let clone = stream.clone();
    drop(stream);
    assert_eq!(
        fx.closes.load(Ordering::SeqCst),
        0,
        "a clone is still alive"
    );
    drop(clone);
    wait_for_closes(&fx).await;
    drop(conn);
}

async fn wait_for_closes(fx: &Fixture) {
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while fx.closes.load(Ordering::SeqCst) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "channel never closed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
