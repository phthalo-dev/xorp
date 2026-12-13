//! TLS certificate trust for Proxmox servers: system trust, pinning by
//! SHA-256 fingerprint, and a record of what each handshake presented.
//!
//! Trust rules (see [`CertTrust`]):
//! - `Pinned(fp)`: only a leaf whose fingerprint is `fp` is accepted. The
//!   chain, names and validity dates are not consulted, so a self-signed
//!   Proxmox certificate works once pinned.
//! - `System { last }`: the base (platform) verifier decides in full,
//!   hostname included. A rejection of a different leaf is reported as a
//!   mismatch against `last`; a rejection of `last` itself (expired, or a
//!   different host name) is reported as untrusted.
//! - `Unknown`: the base verifier decides. A rejection is reported as
//!   untrusted, carrying the presented fingerprint so the user can pin it.
//!
//! In every mode the handshake signature is verified against the presented
//! certificate's public key with the provider's algorithms. Pinning replaces
//! chain and name validation only; the server must still prove it holds the
//! certificate's private key. Verification is never disabled.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, OtherError,
};
use sha2::{Digest, Sha256};

/// SHA-256 of a certificate's DER. Displays and parses in Proxmox's format:
/// 32 uppercase hex pairs joined by `:`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of_der(der: &[u8]) -> Fingerprint {
        let digest = Sha256::digest(der);
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(&digest);
        Fingerprint(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, b) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(":")?;
            }
            write!(f, "{b:02X}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a SHA-256 fingerprint (expected 32 hex pairs joined by ':')")]
pub struct FingerprintParseError;

impl FromStr for Fingerprint {
    type Err = FingerprintParseError;

    /// Accepts exactly 32 two-digit hex pairs separated by `:`, either case.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut bytes = [0u8; 32];
        let mut pairs = s.split(':');
        for byte in bytes.iter_mut() {
            let pair = pairs.next().ok_or(FingerprintParseError)?;
            if pair.len() != 2 || !pair.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(FingerprintParseError);
            }
            *byte = u8::from_str_radix(pair, 16).map_err(|_| FingerprintParseError)?;
        }
        if pairs.next().is_some() {
            return Err(FingerprintParseError);
        }
        Ok(Fingerprint(bytes))
    }
}

/// How a server's certificate is trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CertTrust {
    /// Never connected successfully: the system decides.
    Unknown,
    /// The system trusted it before; `last` is the leaf seen then.
    System { last: Fingerprint },
    /// Only this leaf is accepted.
    Pinned(Fingerprint),
}

/// Why a handshake's certificate was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CertProblem {
    #[error("the server presented an untrusted certificate (SHA-256 {presented})")]
    Untrusted { presented: Fingerprint },
    #[error("the server's certificate changed: expected {expected}, got {presented}")]
    Mismatch {
        expected: Fingerprint,
        presented: Fingerprint,
    },
}

/// One certificate check's record, read consistently by
/// [`TrustObserver::snapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObservedTrust {
    /// Fingerprint of the presented leaf.
    pub presented: Option<Fingerprint>,
    /// Why the certificate was refused, if it was.
    pub problem: Option<CertProblem>,
    /// The base (system) verifier accepted the certificate. Only meaningful
    /// when the connection succeeded.
    pub accepted_by_system: bool,
}

/// What the most recent certificate check saw.
///
/// This is the single source of [`CertProblem`] on every path (pinned,
/// system and unknown). The `rustls::Error` a failed handshake returns is
/// for logs only: on the system and unknown paths it is the base verifier's
/// own error, passed through unchanged so platform detail (expiry, name,
/// chain) is kept; on the pinned path it wraps the `CertProblem`.
///
/// The slot is shared by every handshake made with the `ClientConfig` it
/// came from, so with concurrent handshakes it reflects whichever certificate
/// check ran last. Each check replaces the whole record under one lock.
/// Callers should read it with [`snapshot`](Self::snapshot), which returns
/// one check's record; separate calls to the single-field accessors may
/// straddle a newer check. A resumed TLS session skips the certificate check
/// and leaves the record unchanged.
///
/// The record is written at the certificate check, which precedes the
/// handshake signature check: an accepted certificate here does not by
/// itself mean the handshake completed. Rely on the connection result for
/// that, and on this record for what was presented and why it was refused.
#[derive(Debug, Clone, Default)]
pub struct TrustObserver(Arc<Mutex<ObservedTrust>>);

impl TrustObserver {
    fn lock(&self) -> MutexGuard<'_, ObservedTrust> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, observed: ObservedTrust) {
        *self.lock() = observed;
    }

    /// The most recent check's whole record, read under one lock. Prefer
    /// this to the single-field accessors.
    pub fn snapshot(&self) -> ObservedTrust {
        self.lock().clone()
    }

    /// Fingerprint of the leaf presented in the most recent check.
    pub fn presented(&self) -> Option<Fingerprint> {
        self.lock().presented
    }

    /// Set when the most recent check refused the certificate.
    pub fn problem(&self) -> Option<CertProblem> {
        self.lock().problem.clone()
    }

    /// True when the most recent check accepted the certificate through the
    /// base (system) verifier, as opposed to a pin.
    ///
    /// Only meaningful when the connection succeeded: the certificate check
    /// runs before the handshake signature check, so this can be true for a
    /// handshake that then failed (for example, a server that presents a
    /// trusted certificate without holding its key).
    pub fn accepted_by_system(&self) -> bool {
        self.lock().accepted_by_system
    }
}

/// A `ServerCertVerifier` applying [`CertTrust`] on top of a base verifier.
pub struct TrustVerifier {
    trust: CertTrust,
    base: Arc<dyn ServerCertVerifier>,
    algorithms: WebPkiSupportedAlgorithms,
    observer: TrustObserver,
}

impl fmt::Debug for TrustVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustVerifier")
            .field("trust", &self.trust)
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

fn provider() -> CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

impl TrustVerifier {
    /// `base` decides system trust (the platform verifier in the app).
    /// Handshake signatures are checked with the aws-lc-rs provider's
    /// algorithms in every mode.
    pub fn new(trust: CertTrust, base: Arc<dyn ServerCertVerifier>) -> (Arc<Self>, TrustObserver) {
        let observer = TrustObserver::default();
        let verifier = Arc::new(TrustVerifier {
            trust,
            base,
            algorithms: provider().signature_verification_algorithms,
            observer: observer.clone(),
        });
        (verifier, observer)
    }

    fn refuse(&self, presented: Fingerprint, problem: CertProblem) {
        self.observer.record(ObservedTrust {
            presented: Some(presented),
            problem: Some(problem),
            accepted_by_system: false,
        });
    }

    fn accept(&self, presented: Fingerprint, by_system: bool) {
        self.observer.record(ObservedTrust {
            presented: Some(presented),
            problem: None,
            accepted_by_system: by_system,
        });
    }
}

impl ServerCertVerifier for TrustVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = Fingerprint::of_der(end_entity.as_ref());
        match &self.trust {
            CertTrust::Pinned(expected) => {
                // The pin is the only criterion for the certificate itself.
                // Possession of its key is still proven by the signature
                // checks below.
                if presented == *expected {
                    self.accept(presented, false);
                    Ok(ServerCertVerified::assertion())
                } else {
                    let problem = CertProblem::Mismatch {
                        expected: *expected,
                        presented,
                    };
                    self.refuse(presented, problem.clone());
                    Err(rustls::Error::InvalidCertificate(CertificateError::Other(
                        OtherError(Arc::new(problem)),
                    )))
                }
            }
            CertTrust::System { .. } | CertTrust::Unknown => {
                match self.base.verify_server_cert(
                    end_entity,
                    intermediates,
                    server_name,
                    ocsp_response,
                    now,
                ) {
                    Ok(verified) => {
                        self.accept(presented, true);
                        Ok(verified)
                    }
                    Err(err) => {
                        let problem = match &self.trust {
                            // The platform rejected the very certificate it
                            // accepted before (expired, or a different host
                            // name): it hasn't changed, it is untrusted.
                            CertTrust::System { last } if *last != presented => {
                                CertProblem::Mismatch {
                                    expected: *last,
                                    presented,
                                }
                            }
                            _ => CertProblem::Untrusted { presented },
                        };
                        self.refuse(presented, problem);
                        Err(err)
                    }
                }
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algorithms.supported_schemes()
    }

    fn root_hint_subjects(&self) -> Option<&[DistinguishedName]> {
        match self.trust {
            CertTrust::Pinned(_) => None,
            _ => self.base.root_hint_subjects(),
        }
    }
}

/// Production client config: aws-lc-rs installed on this config (not
/// process-wide) and the platform verifier as the system base. `Err` if
/// the platform verifier can't be built: the caller reports it, never
/// panics.
pub fn client_config(trust: CertTrust) -> Result<(ClientConfig, TrustObserver), rustls::Error> {
    let base = rustls_platform_verifier::Verifier::new(Arc::new(provider()))?;
    client_config_with_base(trust, Arc::new(base))
}

/// Client config over an explicit base verifier (tests use a webpki verifier
/// over a test CA).
pub fn client_config_with_base(
    trust: CertTrust,
    base: Arc<dyn ServerCertVerifier>,
) -> Result<(ClientConfig, TrustObserver), rustls::Error> {
    let (verifier, observer) = TrustVerifier::new(trust, base);
    let config = ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok((config, observer))
}
