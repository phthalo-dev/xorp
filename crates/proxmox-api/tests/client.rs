//! The API client against a local TLS server on 127.0.0.1 (ephemeral port)
//! answering canned HTTP/1.1 responses. No real host is ever contacted.
mod support;

use std::time::Duration;

use proxmox_api::client::{ApiClient, Endpoint, PowerAction, Secret};
use proxmox_api::error::ApiError;
use proxmox_api::model::{ConfigApplied, ConfigEdit, GuestKind, Resource, Timeframe};
use proxmox_api::tls::{CertProblem, CertTrust, Fingerprint};
use proxmox_api::upid::Upid;
use support::*;

const HOST: &str = "127.0.0.1";
const TOKEN_ID: &str = "root@pam!xorp";
const SECRET: &str = "s3cret";
const FORBIDDEN_REASON: &str = "Permission check failed (/vms/100, VM.PowerMgmt)";

fn fx(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn endpoint(port: u16) -> Endpoint {
    Endpoint {
        host: HOST.to_string(),
        port,
        token_id: TOKEN_ID.to_string(),
    }
}

/// A CA-signed server (system-trusted in tests) answering with `handler`.
async fn trusted_server<F>(handler: F) -> (TestCa, HttpServer)
where
    F: Fn(&HttpRequest) -> Reply + Send + Sync + 'static,
{
    let ca = TestCa::new();
    let leaf = ca.leaf(&["localhost", HOST]);
    let server = serve_http(&leaf, handler).await;
    (ca, server)
}

fn client(ca: &TestCa, server: &HttpServer) -> ApiClient {
    ApiClient::with_base_verifier(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap()
    .0
}

#[tokio::test]
async fn sends_token_header_and_parses() {
    let (ca, server) = trusted_server(|req| {
        if req.header("authorization") != Some("PVEAPIToken=root@pam!xorp=s3cret") {
            return reply("401 No ticket", "{\"data\":null}");
        }
        match (req.method.as_str(), req.target.as_str()) {
            ("GET", "/api2/json/cluster/resources") => ok(&fx("resources_handwritten.json")),
            ("GET", "/api2/json/version") => ok(&fx("version_handwritten.json")),
            _ => reply("404 Not Found", "{\"data\":null}"),
        }
    })
    .await;
    let api = client(&ca, &server);

    let resources = api.cluster_resources().await.unwrap();
    assert_eq!(resources.len(), 7);
    assert!(matches!(resources[0], Resource::Node { .. }));

    let version = api.version().await.unwrap();
    assert_eq!(version.version, "9.0.3");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for req in &requests {
        assert_eq!(
            req.header("authorization"),
            Some("PVEAPIToken=root@pam!xorp=s3cret")
        );
    }
}

#[tokio::test]
async fn power_posts_to_the_right_path() {
    let (ca, server) = trusted_server(|req| match (req.method.as_str(), req.target.as_str()) {
        ("POST", "/api2/json/nodes/pve1/lxc/200/status/start") => {
            ok(&fx("upid_response_handwritten.json"))
        }
        _ => reply("404 Not Found", "{\"data\":null}"),
    })
    .await;
    let api = client(&ca, &server);

    let upid = api
        .power("pve1", GuestKind::Lxc, 200, PowerAction::Start)
        .await
        .unwrap();
    assert_eq!(
        upid,
        Upid("UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam!xorp:".into())
    );
}

#[test]
fn power_action_path_segments() {
    assert_eq!(PowerAction::Start.path(), "start");
    assert_eq!(PowerAction::Shutdown.path(), "shutdown");
    assert_eq!(PowerAction::Stop.path(), "stop");
    assert_eq!(PowerAction::Reboot.path(), "reboot");
}

#[tokio::test]
async fn other_endpoints_hit_their_paths() {
    let upid = "UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam!xorp:";
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/cluster/status" => ok(&fx("cluster_status_cluster_handwritten.json")),
        "/api2/json/cluster/tasks" => ok(&fx("cluster_tasks_handwritten.json")),
        t if t.starts_with("/api2/json/nodes/pve1/tasks/") && t.ends_with("/status") => {
            ok(&fx("task_status_stopped_handwritten.json"))
        }
        t if t.starts_with("/api2/json/nodes/pve1/tasks/") && t.contains("/log?") => {
            ok(&fx("task_log_handwritten.json"))
        }
        _ => reply("404 Not Found", "{\"data\":null}"),
    })
    .await;
    let api = client(&ca, &server);
    let upid = Upid(upid.into());

    assert!(!api.cluster_status().await.unwrap().nodes.is_empty());
    assert!(!api.cluster_tasks().await.unwrap().is_empty());
    api.task_status("pve1", &upid).await.unwrap();
    assert!(!api.task_log("pve1", &upid, 50).await.unwrap().is_empty());

    let targets: Vec<String> = server.requests().into_iter().map(|r| r.target).collect();
    // The UPID is one path segment; every character in it is legal there.
    assert_eq!(
        targets[2],
        format!("/api2/json/nodes/pve1/tasks/{}/status", upid.0)
    );
    assert_eq!(
        targets[3],
        format!("/api2/json/nodes/pve1/tasks/{}/log?limit=50", upid.0)
    );
}

#[tokio::test]
async fn maps_401_403_timeout_connect() {
    // 401
    let (ca, server) = trusted_server(|_| reply("401 No ticket", "{\"data\":null}")).await;
    let err = client(&ca, &server).version().await.unwrap_err();
    assert!(matches!(err, ApiError::Unauthorized { ref host } if host == HOST));
    assert_eq!(
        err.message(),
        "Proxmox rejected the API token for 127.0.0.1. Check the token ID and secret."
    );

    // 403 with Proxmox's reason in the status line.
    let (ca, server) =
        trusted_server(|_| reply(&format!("403 {FORBIDDEN_REASON}"), "{\"data\":null}")).await;
    let err = client(&ca, &server)
        .power("pve1", GuestKind::Qemu, 100, PowerAction::Stop)
        .await
        .unwrap_err();
    match &err {
        ApiError::Forbidden { host, reason } => {
            assert_eq!(host, HOST);
            assert_eq!(reason, FORBIDDEN_REASON);
        }
        other => panic!("expected Forbidden, got {other:?}"),
    }
    assert_eq!(
        err.message(),
        "The API token can't do that on 127.0.0.1: Permission check failed (/vms/100, VM.PowerMgmt)"
    );

    // A server that never answers.
    let (ca, server) = trusted_server(|_| Reply::Hang).await;
    let (api, _) = ApiClient::with_base_verifier_and_timeout(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
        Duration::from_millis(300),
    )
    .unwrap();
    let err = api.version().await.unwrap_err();
    assert!(
        matches!(err, ApiError::Timeout { ref host } if host == HOST),
        "{err:?}"
    );
    assert_eq!(err.message(), "127.0.0.1 didn't answer within 10 seconds.");

    // A closed port.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let ca = TestCa::new();
    let (api, _) = ApiClient::with_base_verifier(
        endpoint(port),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap();
    let err = api.version().await.unwrap_err();
    match &err {
        ApiError::Connect { host, detail } => {
            assert_eq!(host, HOST);
            assert!(!detail.is_empty());
            assert_eq!(err.message(), format!("Couldn't reach 127.0.0.1: {detail}"));
        }
        other => panic!("expected Connect, got {other:?}"),
    }
}

#[tokio::test]
async fn forbidden_falls_back_to_body_message() {
    let (ca, server) = trusted_server(|_| {
        reply(
            "403 Forbidden",
            "{\"data\":null,\"message\":\"no permission\\n\"}",
        )
    })
    .await;
    let err = client(&ca, &server).version().await.unwrap_err();
    assert!(
        matches!(err, ApiError::Forbidden { ref reason, .. } if reason == "no permission"),
        "{err:?}"
    );
}

#[tokio::test]
async fn other_statuses_are_http_errors_with_reason() {
    let (ca, server) = trusted_server(|_| reply("500 VM 100 not running", "{\"data\":null}")).await;
    let err = client(&ca, &server).version().await.unwrap_err();
    match &err {
        ApiError::Http {
            host,
            status,
            reason,
        } => {
            assert_eq!(host, HOST);
            assert_eq!(*status, 500);
            assert_eq!(reason, "VM 100 not running");
        }
        other => panic!("expected Http, got {other:?}"),
    }
}

#[tokio::test]
async fn bad_json_is_a_parse_error() {
    let (ca, server) = trusted_server(|_| ok("{\"nope\":1}")).await;
    let err = client(&ca, &server).version().await.unwrap_err();
    assert!(
        matches!(err, ApiError::Parse { ref host, .. } if host == HOST),
        "{err:?}"
    );
}

#[tokio::test]
async fn cert_problems_surface() {
    let ca = TestCa::new();
    let s = self_signed(&["localhost", HOST]);
    let presented = Fingerprint::of_der(s.cert.as_ref());
    let server = serve_http(&s, |_| ok(&fx("version_handwritten.json"))).await;

    let (api, observer) = ApiClient::with_base_verifier(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap();
    let err = api.version().await.unwrap_err();
    match &err {
        ApiError::Cert { host, problem } => {
            assert_eq!(host, HOST);
            assert_eq!(*problem, CertProblem::Untrusted { presented });
        }
        other => panic!("expected Cert, got {other:?}"),
    }
    assert_eq!(
        err.message(),
        format!("127.0.0.1 presented a certificate your Mac doesn't trust.\nSHA-256 {presented}")
    );
    assert!(err.message().contains(&presented.to_string()));
    assert_eq!(
        observer.snapshot().problem,
        Some(CertProblem::Untrusted { presented })
    );
    assert!(server.requests().is_empty());

    // Pinning that fingerprint in a new client lets the same server through.
    let (api, observer) = ApiClient::with_base_verifier(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Pinned(presented),
        ca.base_verifier(),
    )
    .unwrap();
    let (version, seen) = api.probe().await.unwrap();
    assert_eq!(version.version, "9.0.3");
    assert_eq!(seen.presented, Some(presented));
    assert!(!seen.accepted_by_system);
    assert_eq!(
        observer.snapshot(),
        Default::default(),
        "the probe's handshake is recorded apart"
    );
}

#[tokio::test]
async fn probe_has_its_own_trust_record() {
    let (ca, server) = trusted_server(|_| ok(&fx("version_handwritten.json"))).await;
    let (api, observer) = ApiClient::with_base_verifier(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap();

    // The probe's handshake doesn't touch the ordinary calls' record...
    let (_, seen) = api.probe().await.unwrap();
    assert!(seen.accepted_by_system && seen.presented.is_some());
    assert_eq!(observer.snapshot(), Default::default());

    // ...and theirs, even a refusal, doesn't touch the probe's.
    api.version().await.unwrap();
    assert_eq!(observer.snapshot(), seen);
    server.stop().await;
    // The same client meets an untrusted certificate at the same address:
    // its ordinary call is refused and records that, the probe's record
    // stays as its own handshake left it.
    let port = server.addr.port();
    let untrusted = self_signed(&["localhost", HOST]);
    let swapped = serve_http_on(port, &untrusted, |_| ok(&fx("version_handwritten.json"))).await;
    assert!(matches!(api.version().await, Err(ApiError::Cert { .. })));
    assert!(observer.snapshot().problem.is_some());
    assert_eq!(api.probe_record(), seen, "the probe's record is untouched");
    swapped.stop().await;
    let s = self_signed(&["localhost", HOST]);
    let bad = serve_http(&s, |_| ok(&fx("version_handwritten.json"))).await;
    let (other, other_observer) = ApiClient::with_base_verifier(
        endpoint(bad.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap();
    assert!(matches!(other.version().await, Err(ApiError::Cert { .. })));
    assert!(other_observer.snapshot().problem.is_some());
    // A probe failing on that host reports the refusal from its own record.
    assert!(matches!(other.probe().await, Err(ApiError::Cert { .. })));
}

#[tokio::test]
async fn probe_reports_system_trust() {
    let (ca, server) = trusted_server(|_| ok(&fx("version_handwritten.json"))).await;
    let (version, seen) = client(&ca, &server).probe().await.unwrap();
    assert_eq!(version.version, "9.0.3");
    assert!(seen.accepted_by_system);
    assert_eq!(seen.problem, None);
}

#[test]
fn mismatch_message_formats_fingerprints() {
    let expected: Fingerprint = ["AB"; 32].join(":").parse().unwrap();
    let presented: Fingerprint = ["0C"; 32].join(":").parse().unwrap();
    let err = ApiError::Cert {
        host: "pve.example".into(),
        problem: CertProblem::Mismatch {
            expected,
            presented,
        },
    };
    assert_eq!(
        err.message(),
        format!(
            "The certificate for pve.example changed. Expected {expected}, got {presented}. \
             Xorp won't connect until you trust the new one from the server's menu."
        )
    );
}

#[test]
fn ipv6_hosts_are_bracketed() {
    let ep = Endpoint {
        host: "fd00::1".into(),
        port: 8006,
        token_id: TOKEN_ID.into(),
    };
    assert_eq!(ep.base_url(), "https://[fd00::1]:8006/api2/json");
    let ep = Endpoint {
        host: "pve.example".into(),
        port: 8006,
        token_id: TOKEN_ID.into(),
    };
    assert_eq!(ep.base_url(), "https://pve.example:8006/api2/json");
    let ep = Endpoint {
        host: "[fd00::1]".into(),
        port: 8006,
        token_id: TOKEN_ID.into(),
    };
    assert_eq!(ep.base_url(), "https://[fd00::1]:8006/api2/json");
}

#[tokio::test]
async fn secret_never_in_debug_or_errors() {
    let secret = Secret::new(SECRET);
    assert_eq!(format!("{secret:?}"), "Secret(…)");
    let ep = endpoint(1);
    assert!(!format!("{ep:?}").contains(SECRET));

    let mut errors = Vec::new();

    let (ca, server) = trusted_server(|_| reply("401 No ticket", "{\"data\":null}")).await;
    let api = client(&ca, &server);
    assert!(!format!("{api:?}").contains(SECRET));
    errors.push(api.version().await.unwrap_err());

    let (ca, server) =
        trusted_server(|_| reply(&format!("403 {FORBIDDEN_REASON}"), "{\"data\":null}")).await;
    errors.push(client(&ca, &server).version().await.unwrap_err());

    let (ca, server) = trusted_server(|_| reply("500 Internal", "{}")).await;
    errors.push(client(&ca, &server).version().await.unwrap_err());

    let (ca, server) = trusted_server(|_| ok("not json")).await;
    errors.push(client(&ca, &server).version().await.unwrap_err());

    let s = self_signed(&["localhost", HOST]);
    let server = serve_http(&s, |_| ok("{}")).await;
    errors.push(client(&ca, &server).version().await.unwrap_err());

    let (ca, server) = trusted_server(|_| Reply::Hang).await;
    let (api, _) = ApiClient::with_base_verifier_and_timeout(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
        Duration::from_millis(200),
    )
    .unwrap();
    errors.push(api.version().await.unwrap_err());

    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let (api, _) = ApiClient::with_base_verifier(
        endpoint(port),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap();
    errors.push(api.version().await.unwrap_err());

    assert_eq!(errors.len(), 7);
    for err in &errors {
        for text in [err.message(), err.to_string(), format!("{err:?}")] {
            assert!(!text.contains(SECRET), "secret leaked in {text:?}");
        }
    }
}

#[tokio::test]
async fn stale_cert_problem_does_not_mask_connect_failure() {
    let ca = TestCa::new();
    let s = self_signed(&["localhost", HOST]);
    let server = serve_http(&s, |_| ok(&fx("version_handwritten.json"))).await;
    let (api, observer) = ApiClient::with_base_verifier(
        endpoint(server.addr.port()),
        Secret::new(SECRET),
        CertTrust::Unknown,
        ca.base_verifier(),
    )
    .unwrap();
    assert!(matches!(
        api.version().await.unwrap_err(),
        ApiError::Cert { .. }
    ));

    // The host goes away; the observer still holds the old refusal.
    server.stop().await;
    assert!(observer.snapshot().problem.is_some());
    let err = api.version().await.unwrap_err();
    assert!(matches!(err, ApiError::Connect { .. }), "{err:?}");
    let err = api.probe().await.unwrap_err();
    assert!(matches!(err, ApiError::Connect { .. }), "{err:?}");
}

#[tokio::test]
async fn probe_can_repeat() {
    let (ca, server) = trusted_server(|_| ok(&fx("version_handwritten.json"))).await;
    let api = client(&ca, &server);
    api.probe().await.unwrap();
    api.probe().await.unwrap();
    // Smoke test only: this server closes every connection after one
    // answer, so it cannot tell pooled from fresh connections.
    assert_eq!(server.requests().len(), 2);
}

#[test]
fn rejects_hosts_that_are_not_just_a_host() {
    let ca = TestCa::new();
    for host in ["pve/x", "user@pve", "pve:9000", "pve?x", "pve#x", ""] {
        let ep = Endpoint {
            host: host.into(),
            port: 8006,
            token_id: TOKEN_ID.into(),
        };
        match ApiClient::with_base_verifier(
            ep,
            Secret::new(SECRET),
            CertTrust::Unknown,
            ca.base_verifier(),
        ) {
            Err(err @ ApiError::Connect { .. }) => {
                assert_eq!(
                    err.message(),
                    format!("Couldn't reach {host}: invalid host name")
                );
            }
            other => panic!("{host:?}: expected Connect, got {other:?}"),
        }
    }
    for host in ["PVE.Example", "fd00:0::1", "[fd00::1]", "10.0.0.5", "pve"] {
        let ep = Endpoint {
            host: host.into(),
            port: 8006,
            token_id: TOKEN_ID.into(),
        };
        assert!(
            ApiClient::with_base_verifier(
                ep,
                Secret::new(SECRET),
                CertTrust::Unknown,
                ca.base_verifier()
            )
            .is_ok(),
            "{host:?} should be accepted"
        );
    }
}

// ---- guest detail -------------------------------------------------------------

const UPID: &str = "UPID:pve1:0003A1B2:01C2CFE4:67A2F000:qmstart:101:root@pam!xorp:";

fn not_found() -> Reply {
    reply("404 Not Found", "{\"data\":null}")
}

#[tokio::test]
async fn guest_paths_are_encoded() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve%201/qemu/101/config" => ok(&fx("qemu_config_handwritten.json")),
        "/api2/json/nodes/pve%201/qemu/101/status/current" => {
            ok(&fx("guest_status_qemu_handwritten.json"))
        }
        "/api2/json/nodes/pve%201/qemu/101/agent/network-get-interfaces" => {
            ok(&fx("agent_interfaces_handwritten.json"))
        }
        "/api2/json/nodes/pve%201/lxc/200/interfaces" => ok(&fx("lxc_interfaces_handwritten.json")),
        "/api2/json/nodes/pve%201/qemu/101/pending" => ok(&fx("pending_handwritten.json")),
        "/api2/json/nodes/pve%201/qemu/101/snapshot" => ok(&fx("snapshots_handwritten.json")),
        _ => not_found(),
    })
    .await;
    let api = client(&ca, &server);
    let config = api
        .guest_config("pve 1", GuestKind::Qemu, 101)
        .await
        .unwrap();
    assert!(config.digest.starts_with("a1b2"));
    assert!(
        api.guest_status("pve 1", GuestKind::Qemu, 101)
            .await
            .unwrap()
            .agent
    );
    let ifaces = api
        .guest_interfaces("pve 1", GuestKind::Qemu, 101)
        .await
        .unwrap();
    assert_eq!(ifaces.len(), 4);
    let ifaces = api
        .guest_interfaces("pve 1", GuestKind::Lxc, 200)
        .await
        .unwrap();
    assert_eq!(ifaces.len(), 3);
    assert_eq!(
        api.guest_pending("pve 1", GuestKind::Qemu, 101)
            .await
            .unwrap()
            .len(),
        4
    );
    let (snaps, current) = api.snapshots("pve 1", GuestKind::Qemu, 101).await.unwrap();
    assert_eq!((snaps.len(), current.as_deref()), (2, Some("pre-upgrade")));
    assert!(server.requests().iter().all(|r| r.method == "GET"));
}

fn edit() -> ConfigEdit {
    ConfigEdit {
        digest: "d1".into(),
        set: vec![("cores".into(), "4".into())],
        delete: vec!["net1".into(), "serial0".into()],
    }
}

#[tokio::test]
async fn set_config_qemu_posts_form() {
    let (ca, server) = trusted_server(|req| match (req.method.as_str(), req.target.as_str()) {
        ("POST", "/api2/json/nodes/pve1/qemu/101/config") => {
            ok(&fx("upid_response_handwritten.json"))
        }
        _ => not_found(),
    })
    .await;
    let applied = client(&ca, &server)
        .set_guest_config("pve1", GuestKind::Qemu, 101, &edit())
        .await
        .unwrap();
    assert_eq!(applied, ConfigApplied::Task(Upid(UPID.into())));
    let req = &server.requests()[0];
    assert_eq!(req.method, "POST");
    assert_eq!(
        req.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        String::from_utf8(req.body.clone()).unwrap(),
        "digest=d1&cores=4&delete=net1%2Cserial0"
    );
}

#[tokio::test]
async fn set_config_lxc_puts() {
    let (ca, server) = trusted_server(|req| match (req.method.as_str(), req.target.as_str()) {
        ("PUT", "/api2/json/nodes/pve1/lxc/200/config") => ok("{\"data\":null}"),
        _ => not_found(),
    })
    .await;
    let mut e = edit();
    e.delete.clear();
    let applied = client(&ca, &server)
        .set_guest_config("pve1", GuestKind::Lxc, 200, &e)
        .await
        .unwrap();
    assert_eq!(applied, ConfigApplied::Done);
    assert_eq!(
        String::from_utf8(server.requests()[0].body.clone()).unwrap(),
        "digest=d1&cores=4"
    );
}

#[tokio::test]
async fn invalid_maps_field_errors() {
    let (ca, server) = trusted_server(|_| {
        reply(
            "400 Parameter verification failed.",
            "{\"data\":null,\"errors\":{\"cores\":\"value must be >= 1\"}}",
        )
    })
    .await;
    let err = client(&ca, &server)
        .set_guest_config("pve1", GuestKind::Qemu, 101, &edit())
        .await
        .unwrap_err();
    match &err {
        ApiError::Invalid { reason, fields, .. } => {
            assert_eq!(reason, "Parameter verification failed.");
            assert_eq!(fields["cores"], "value must be >= 1");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
    assert_eq!(err.message(), "Parameter verification failed.");
    assert_eq!(err.host(), HOST);

    // A 400 without field errors stays a plain HTTP error.
    let (ca, server) = trusted_server(|_| reply("400 Bad Request", "{\"data\":null}")).await;
    let err = client(&ca, &server)
        .guest_config("pve1", GuestKind::Qemu, 101)
        .await
        .unwrap_err();
    assert!(matches!(err, ApiError::Http { status: 400, .. }), "{err:?}");
}

#[tokio::test]
async fn snapshot_name_is_a_path_segment() {
    let (ca, server) = trusted_server(|_| ok(&fx("upid_response_handwritten.json"))).await;
    let upid = client(&ca, &server)
        .rollback_snapshot("pve1", GuestKind::Qemu, 101, "pre-upgrade")
        .await
        .unwrap();
    assert_eq!(upid, Upid(UPID.into()));
    let req = &server.requests()[0];
    assert_eq!(req.method, "POST");
    assert_eq!(
        req.target,
        "/api2/json/nodes/pve1/qemu/101/snapshot/pre-upgrade/rollback"
    );
}

#[tokio::test]
async fn delete_snapshot_uses_delete() {
    let (ca, server) = trusted_server(|_| ok(&fx("upid_response_handwritten.json"))).await;
    client(&ca, &server)
        .delete_snapshot("pve1", GuestKind::Lxc, 200, "base")
        .await
        .unwrap();
    let req = &server.requests()[0];
    assert_eq!(req.method, "DELETE");
    assert_eq!(req.target, "/api2/json/nodes/pve1/lxc/200/snapshot/base");
}

#[tokio::test]
async fn create_snapshot_lxc_omits_vmstate() {
    let (ca, server) = trusted_server(|_| ok(&fx("upid_response_handwritten.json"))).await;
    let api = client(&ca, &server);
    api.create_snapshot("pve1", GuestKind::Lxc, 200, "s1", "a note", true)
        .await
        .unwrap();
    api.create_snapshot("pve1", GuestKind::Qemu, 101, "s2", "", true)
        .await
        .unwrap();
    let bodies: Vec<String> = server
        .requests()
        .iter()
        .map(|r| String::from_utf8(r.body.clone()).unwrap())
        .collect();
    assert_eq!(bodies[0], "snapname=s1&description=a+note");
    assert_eq!(bodies[1], "snapname=s2&vmstate=1");
    assert!(server.requests().iter().all(|r| r.method == "POST"));
}

#[tokio::test]
async fn rrd_query_has_timeframe_and_cf() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve1/rrddata?timeframe=day&cf=AVERAGE" => {
            ok(&fx("node_rrd_pve9_handwritten.json"))
        }
        _ => not_found(),
    })
    .await;
    let rows = client(&ca, &server)
        .node_rrd("pve1", Timeframe::Day)
        .await
        .unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn storage_rrd_path() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve1/storage/local-lvm/rrddata?timeframe=week&cf=AVERAGE" => {
            ok(&fx("storage_rrd_handwritten.json"))
        }
        _ => not_found(),
    })
    .await;
    let rows = client(&ca, &server)
        .storage_rrd("pve1", "local-lvm", Timeframe::Week)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
}

#[tokio::test]
async fn guest_rrd_path_lxc() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve1/lxc/200/rrddata?timeframe=hour&cf=AVERAGE" => {
            ok(&fx("guest_rrd_handwritten.json"))
        }
        "/api2/json/nodes/pve1/qemu/101/rrddata?timeframe=year&cf=AVERAGE" => {
            ok(&fx("guest_rrd_handwritten.json"))
        }
        _ => not_found(),
    })
    .await;
    let api = client(&ca, &server);
    let rows = api
        .guest_rrd("pve1", GuestKind::Lxc, 200, Timeframe::Hour)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    api.guest_rrd("pve1", GuestKind::Qemu, 101, Timeframe::Year)
        .await
        .unwrap();
}

#[tokio::test]
async fn storage_content_path_encoded() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve1/storage/nfs%20backup/content" => {
            ok(&fx("storage_content_handwritten.json"))
        }
        _ => not_found(),
    })
    .await;
    let v = client(&ca, &server)
        .storage_content("pve1", "nfs backup")
        .await
        .unwrap();
    assert_eq!(v.len(), 5);
}

#[tokio::test]
async fn node_zfs_path() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve1/disks/zfs" => ok(&fx("node_zfs_handwritten.json")),
        _ => not_found(),
    })
    .await;
    let pools = client(&ca, &server).node_zfs("pve1").await.unwrap();
    assert_eq!(pools.len(), 2);
}

#[tokio::test]
async fn node_disks_path() {
    let (ca, server) = trusted_server(|req| match req.target.as_str() {
        "/api2/json/nodes/pve1/disks/list" => ok(&fx("node_disks_handwritten.json")),
        _ => not_found(),
    })
    .await;
    let disks = client(&ca, &server).node_disks("pve1").await.unwrap();
    assert_eq!(disks.len(), 3);
}

#[tokio::test]
async fn node_tasks_query() {
    let (ca, server) = trusted_server(|_| ok("{\"data\":[]}")).await;
    let tasks = client(&ca, &server)
        .node_tasks("pve1", 1_700_000_000)
        .await
        .unwrap();
    assert!(tasks.is_empty());
    let target = server.requests().remove(0).target;
    let (path, query) = target.split_once('?').expect("query string");
    assert_eq!(path, "/api2/json/nodes/pve1/tasks");
    let pairs: Vec<&str> = query.split('&').collect();
    for want in ["since=1700000000", "limit=500"] {
        assert!(pairs.contains(&want), "{want} missing from {query}");
    }
    assert!(
        !pairs.iter().any(|p| p.starts_with("errors")),
        "errors in {query}"
    );
}

#[tokio::test]
async fn node_disks_403_is_forbidden() {
    let (ca, server) =
        trusted_server(|_| reply(&format!("403 {FORBIDDEN_REASON}"), "{\"data\":null}")).await;
    let err = client(&ca, &server).node_disks("pve1").await.unwrap_err();
    assert!(matches!(err, ApiError::Forbidden { .. }), "got {err:?}");
}
