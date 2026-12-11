//! Tests against a real SSH host. Skipped unless `XORP_TEST_SSH_HOST` is set,
//! e.g. `XORP_TEST_SSH_HOST=root@pve1 cargo test -p xorp-ssh --test live -- --nocapture`.
//! Uses `~/.ssh/config`, `~/.ssh/known_hosts` and the SSH agent.

use std::path::PathBuf;
use std::time::Duration;

use xorp_ssh::{HostSpec, PtyChannel, PtyEvent, SshConnection, SshError, resolve_host};
use xorp_terminal::TermSize;

const TIMEOUT: Duration = Duration::from_secs(10);

fn ssh_dir() -> PathBuf {
    dirs::home_dir().expect("home dir").join(".ssh")
}

/// The host to test against, or `None` (and a note on stderr) to skip.
fn target() -> Option<HostSpec> {
    let Ok(host) = std::env::var("XORP_TEST_SSH_HOST") else {
        eprintln!("skipped: XORP_TEST_SSH_HOST not set");
        return None;
    };
    Some(resolve_host(&host, Some(&ssh_dir().join("config"))).expect("resolve host"))
}

async fn open(spec: &HostSpec) -> (SshConnection, PtyChannel) {
    let conn = tokio::time::timeout(
        TIMEOUT,
        SshConnection::connect(spec, &ssh_dir().join("known_hosts")),
    )
    .await
    .expect("connect timed out")
    .expect("connect");
    let pty = conn
        .open_pty(TermSize { cols: 80, rows: 24 }, None)
        .await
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
async fn connects_and_echoes() {
    let Some(spec) = target() else { return };
    let (_conn, pty) = open(&spec).await;
    pty.write(b"echo xorp-$((40+2))\r".to_vec());
    let mut got = Vec::new();
    while !String::from_utf8_lossy(&got).contains("xorp-42") {
        match next_event(&pty).await {
            PtyEvent::Data(d) => got.extend(d),
            other => panic!("unexpected {other:?}; output so far: {got:?}"),
        }
    }
}

#[tokio::test]
async fn exit_reports_closed() {
    let Some(spec) = target() else { return };
    let (_conn, pty) = open(&spec).await;
    pty.write(b"exit\r".to_vec());
    loop {
        if let PtyEvent::Closed { exit_status, .. } = next_event(&pty).await {
            println!("closed with exit status {exit_status:?}");
            break;
        }
    }
}

#[tokio::test]
async fn unknown_host_errors() {
    let Some(spec) = target() else { return };
    let empty = tempfile::NamedTempFile::new().unwrap();
    let result = tokio::time::timeout(TIMEOUT, SshConnection::connect(&spec, empty.path()))
        .await
        .expect("connect timed out");
    match result {
        Err(SshError::UnknownHostKey { fingerprint, .. }) => println!("presented {fingerprint}"),
        Err(e) => panic!("expected UnknownHostKey, got {e:?}"),
        Ok(_) => panic!("expected UnknownHostKey, got a connection"),
    }
}
