//! Certificate trust against a local TLS server (127.0.0.1, ephemeral port).
//! The "system" verifier in these tests is webpki over a root store holding
//! only the test CA, so S (self-signed) is never system-trusted and C
//! (CA-signed for localhost / 127.0.0.1) always is.
mod support;

use proxmox_api::tls::{
    CertProblem, CertTrust, Fingerprint, ObservedTrust, client_config, client_config_with_base,
};
use support::*;

fn fp(leaf: &Leaf) -> Fingerprint {
    Fingerprint::of_der(leaf.cert.as_ref())
}

#[tokio::test]
async fn unknown_trust_system_cert_ok_records_fp() {
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let server = serve(&c).await;

    let (config, observer) =
        client_config_with_base(CertTrust::Unknown, ca.base_verifier()).unwrap();
    handshake(config, &server, "localhost").await.unwrap();

    assert!(observer.accepted_by_system());
    assert_eq!(observer.presented(), Some(fp(&c)));
    assert_eq!(observer.problem(), None);
}

#[tokio::test]
async fn unknown_trust_self_signed_is_untrusted() {
    let ca = TestCa::new();
    let s = self_signed(&["localhost", "127.0.0.1"]);
    let server = serve(&s).await;

    let (config, observer) =
        client_config_with_base(CertTrust::Unknown, ca.base_verifier()).unwrap();
    assert!(handshake(config, &server, "localhost").await.is_err());

    assert!(!observer.accepted_by_system());
    assert_eq!(observer.presented(), Some(fp(&s)));
    assert_eq!(
        observer.problem(),
        Some(CertProblem::Untrusted { presented: fp(&s) })
    );
}

#[tokio::test]
async fn unknown_trust_system_path_checks_host_name() {
    // A CA-signed certificate for a different name is not system-trusted:
    // the system path delegates hostname checks to the base verifier.
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let server = serve(&c).await;

    let (config, observer) =
        client_config_with_base(CertTrust::Unknown, ca.base_verifier()).unwrap();
    assert!(handshake(config, &server, "pve.invalid").await.is_err());
    assert_eq!(
        observer.problem(),
        Some(CertProblem::Untrusted { presented: fp(&c) })
    );
    assert!(!observer.accepted_by_system());
}

#[tokio::test]
async fn pinned_matches_and_mismatches() {
    let ca = TestCa::new();
    // S's names do not cover what the client connects as.
    let s = self_signed(&["pve1.invalid"]);
    let s2 = self_signed(&["pve1.invalid"]);
    let server_s = serve(&s).await;
    let server_s2 = serve(&s2).await;

    let (config, observer) =
        client_config_with_base(CertTrust::Pinned(fp(&s)), ca.base_verifier()).unwrap();
    handshake(config, &server_s, "127.0.0.1").await.unwrap();
    assert_eq!(observer.presented(), Some(fp(&s)));
    assert_eq!(observer.problem(), None);
    assert!(!observer.accepted_by_system());

    let (config, observer) =
        client_config_with_base(CertTrust::Pinned(fp(&s)), ca.base_verifier()).unwrap();
    assert!(handshake(config, &server_s2, "127.0.0.1").await.is_err());
    assert_eq!(observer.presented(), Some(fp(&s2)));
    assert_eq!(
        observer.problem(),
        Some(CertProblem::Mismatch {
            expected: fp(&s),
            presented: fp(&s2)
        })
    );
}

#[tokio::test]
async fn pinned_rejects_system_trusted_cert_that_is_not_the_pin() {
    // A pin is exclusive: even a certificate the base verifier would accept
    // is refused when it is not the pinned one.
    let ca = TestCa::new();
    let s = self_signed(&["localhost"]);
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let server = serve(&c).await;

    let (config, observer) =
        client_config_with_base(CertTrust::Pinned(fp(&s)), ca.base_verifier()).unwrap();
    assert!(handshake(config, &server, "localhost").await.is_err());
    assert_eq!(
        observer.problem(),
        Some(CertProblem::Mismatch {
            expected: fp(&s),
            presented: fp(&c)
        })
    );
}

#[tokio::test]
async fn system_trusted_then_untrusted_is_mismatch() {
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let c2 = ca.leaf(&["localhost", "127.0.0.1"]);
    let s = self_signed(&["localhost", "127.0.0.1"]);
    let server_s = serve(&s).await;
    let server_c2 = serve(&c2).await;

    let trust = CertTrust::System { last: fp(&c) };
    let (config, observer) = client_config_with_base(trust.clone(), ca.base_verifier()).unwrap();
    assert!(handshake(config, &server_s, "localhost").await.is_err());
    assert_eq!(
        observer.problem(),
        Some(CertProblem::Mismatch {
            expected: fp(&c),
            presented: fp(&s)
        })
    );
    assert!(!observer.accepted_by_system());

    let (config, observer) = client_config_with_base(trust, ca.base_verifier()).unwrap();
    handshake(config, &server_c2, "localhost").await.unwrap();
    assert!(observer.accepted_by_system());
    assert_eq!(observer.presented(), Some(fp(&c2)));
    assert_eq!(observer.problem(), None);
}

async fn impostor_is_rejected(versions: &[&'static rustls::SupportedProtocolVersion]) {
    // The impostor holds a copy of S's certificate (public) but not S's key.
    // The fingerprint matches the pin; the handshake signature must not.
    let ca = TestCa::new();
    let s = self_signed(&["pve1.invalid"]);
    let impostor = serve_with(s.cert.clone(), unrelated_key(), versions).await;

    let (config, _observer) =
        client_config_with_base(CertTrust::Pinned(fp(&s)), ca.base_verifier()).unwrap();
    let err = handshake(config, &impostor, "127.0.0.1")
        .await
        .expect_err("pinned config must not accept a server that can't prove S's key");
    let msg = err.to_string();
    assert!(
        msg.to_lowercase().contains("signature"),
        "expected a signature failure, got: {msg}"
    );

    // Control: the genuine holder of S's key is accepted by the same pin.
    let genuine = serve_with(s.cert.clone(), s.key.clone(), versions).await;
    let (config, _observer) =
        client_config_with_base(CertTrust::Pinned(fp(&s)), ca.base_verifier()).unwrap();
    handshake(config, &genuine, "127.0.0.1").await.unwrap();
}

#[tokio::test]
async fn pinned_rejects_matching_cert_without_key_tls13() {
    impostor_is_rejected(&[&rustls::version::TLS13]).await;
}

#[tokio::test]
async fn pinned_rejects_matching_cert_without_key_tls12() {
    impostor_is_rejected(&[&rustls::version::TLS12]).await;
}

#[tokio::test]
async fn observer_tracks_most_recent_handshake() {
    // One config used twice: the observer reflects the latest handshake.
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let s = self_signed(&["localhost", "127.0.0.1"]);
    let server_c = serve(&c).await;
    let server_s = serve(&s).await;

    let (config, observer) =
        client_config_with_base(CertTrust::Unknown, ca.base_verifier()).unwrap();
    handshake(config.clone(), &server_s, "localhost")
        .await
        .unwrap_err();
    assert_eq!(
        observer.problem(),
        Some(CertProblem::Untrusted { presented: fp(&s) })
    );
    handshake(config, &server_c, "localhost").await.unwrap();
    assert_eq!(observer.problem(), None);
    assert_eq!(observer.presented(), Some(fp(&c)));
    assert!(observer.accepted_by_system());
}

#[test]
fn production_client_config_builds() {
    // Construction only; no connection is made.
    let (config, observer) = client_config(CertTrust::Unknown).unwrap();
    assert!(observer.presented().is_none());
    assert!(!config.crypto_provider().cipher_suites.is_empty());
}

#[test]
fn fingerprint_format_round_trips() {
    let fp = Fingerprint::of_der(b"not really a certificate");
    let s = fp.to_string();
    assert_eq!(s.len(), 32 * 2 + 31);
    assert_eq!(s.matches(':').count(), 31);
    assert_eq!(s.split(':').count(), 32);
    assert!(s.split(':').all(|p| p.len() == 2));
    assert_eq!(s, s.to_uppercase());
    assert!(
        s.chars()
            .all(|c| c == ':' || c.is_ascii_digit() || ('A'..='F').contains(&c))
    );
    assert_eq!(s.parse::<Fingerprint>().unwrap(), fp);

    // Known value: SHA-256("abc").
    let abc = Fingerprint::of_der(b"abc");
    assert_eq!(
        abc.to_string(),
        "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD"
    );
}

#[test]
fn fingerprint_parse_rejects_malformed() {
    let good = Fingerprint::of_der(b"abc").to_string();
    assert!(good.to_lowercase().parse::<Fingerprint>().is_ok());
    for bad in [
        "",
        &good[..good.len() - 3],       // 31 pairs
        &format!("{good}:00"),         // 33 pairs
        &good.replace(':', ""),        // no separators
        &good.replacen(':', "-", 1),   // wrong separator
        &good.replacen("BA", "BG", 1), // non-hex
        &good.replacen("BA", "B", 1),  // short pair
        &format!(" {good}"),           // stray whitespace
    ] {
        assert!(bad.parse::<Fingerprint>().is_err(), "accepted {bad:?}");
    }
}

#[tokio::test]
async fn system_last_rejected_by_platform_is_untrusted_not_mismatch() {
    // The certificate hasn't changed, so "expected X, got X" would be wrong.
    let ca = TestCa::new();

    // Same C, now expired.
    let expired = ca.expired_leaf(&["localhost", "127.0.0.1"]);
    let server = serve(&expired).await;
    let trust = CertTrust::System { last: fp(&expired) };
    let (config, observer) = client_config_with_base(trust, ca.base_verifier()).unwrap();
    assert!(handshake(config, &server, "localhost").await.is_err());
    let seen = observer.snapshot();
    assert_eq!(
        seen.problem,
        Some(CertProblem::Untrusted {
            presented: fp(&expired)
        })
    );
    assert_eq!(seen.presented, Some(fp(&expired)));
    assert!(!seen.accepted_by_system);

    // Same valid C, reached under a host name it doesn't cover.
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let server = serve(&c).await;
    let (config, observer) =
        client_config_with_base(CertTrust::System { last: fp(&c) }, ca.base_verifier()).unwrap();
    assert!(handshake(config, &server, "pve.invalid").await.is_err());
    assert_eq!(
        observer.snapshot().problem,
        Some(CertProblem::Untrusted { presented: fp(&c) })
    );
}

#[tokio::test]
async fn snapshot_reads_one_consistent_record() {
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    let server = serve(&c).await;
    let (config, observer) =
        client_config_with_base(CertTrust::Unknown, ca.base_verifier()).unwrap();
    assert_eq!(observer.snapshot(), ObservedTrust::default());
    handshake(config, &server, "localhost").await.unwrap();
    assert_eq!(
        observer.snapshot(),
        ObservedTrust {
            presented: Some(fp(&c)),
            problem: None,
            accepted_by_system: true,
        }
    );
}

async fn system_path_impostor_is_rejected(trust: CertTrust, c: &Leaf, ca: &TestCa) {
    for versions in [
        &[&rustls::version::TLS13][..],
        &[&rustls::version::TLS12][..],
    ] {
        let impostor = serve_with(c.cert.clone(), unrelated_key(), versions).await;
        let (config, _observer) =
            client_config_with_base(trust.clone(), ca.base_verifier()).unwrap();
        let err = handshake(config, &impostor, "localhost")
            .await
            .expect_err("a server that can't prove C's key must be refused");
        assert!(
            err.to_string().to_lowercase().contains("signature"),
            "expected a signature failure, got: {err}"
        );
    }
}

#[tokio::test]
async fn unknown_trust_rejects_system_cert_without_key() {
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    system_path_impostor_is_rejected(CertTrust::Unknown, &c, &ca).await;
}

#[tokio::test]
async fn system_trust_rejects_system_cert_without_key() {
    let ca = TestCa::new();
    let c = ca.leaf(&["localhost", "127.0.0.1"]);
    system_path_impostor_is_rejected(CertTrust::System { last: fp(&c) }, &c, &ca).await;
}
