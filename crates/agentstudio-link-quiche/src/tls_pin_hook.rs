//! The gateway's proof that it reached the machine Central introduced
//! (R40; pq-cryptography R5; DEL-02 receipt §7.1), on stock tokio-quiche's
//! public `ConnectionHook`.
//!
//! - **Pin:** the hook returns its own `boring` context whose verify callback
//!   compares the leaf's raw public key with the pinned record's and refuses
//!   the handshake (`BAD_CERTIFICATE`) on any difference. Peer signatures are
//!   restricted to ML-DSA-65, so the far end proves it holds that key in its
//!   TLS 1.3 `CertificateVerify`. tokio-quiche calls the hook only when the
//!   client names certificate paths (`settings/config.rs:127-132`), so the
//!   gateway passes paths the hook never reads.
//! - **Presentation gate:** after the handshake, nothing is sent unless the
//!   connection is established, not in early data, not resumed (a resumed
//!   session skipped `CertificateVerify`), the peer signed with ML-DSA-65,
//!   the leaf key is the pin, and the pin is still current in the directory.

use std::sync::{Arc, Mutex, PoisonError};

use agentstudio_link_core::{MachineFeedState, PeerIdentity, PeerIdentityNotCurrent};
use boring::ssl::{
    SslAlert, SslContextBuilder, SslMethod, SslRef, SslSignatureAlgorithm, SslVerifyError,
    SslVerifyMode,
};
use boring::x509::{X509, X509Ref};
use tokio_quiche::quic::{ConnectionHook, QuicheConnection};
use tokio_quiche::settings::TlsCertificatePaths;
use workspace_capability_ticket::ML_DSA_65_PUBLIC_KEY_BYTES;

use crate::peer_directory_feed::PeerDirectory;

/// The IANA code point of the X25519MLKEM768 key exchange group.
pub const X25519_MLKEM768_GROUP: u16 = 0x11ec;

/// The SHA-256 of a raw public key: how a key is named in verdicts and
/// proofs without carrying all 1,952 bytes.
pub type KeyDigest = [u8; 32];

pub fn key_digest(raw_public_key: &[u8]) -> KeyDigest {
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, raw_public_key);
    let mut named = [0_u8; 32];
    named.copy_from_slice(digest.as_ref());
    named
}

/// What the verify callback found in the far end's certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinVerdict {
    Matched,
    /// The far end showed another key, named here; the handshake was
    /// refused with `BAD_CERTIFICATE`.
    PinMismatch {
        presented: KeyDigest,
    },
    NoPeerCertificate,
    PeerKeyUnreadable,
}

/// The leaf's raw public key, or why it could not be read.
fn raw_public_key_of(leaf: &X509Ref) -> Result<Vec<u8>, PinVerdict> {
    let key = leaf
        .public_key()
        .map_err(|_| PinVerdict::PeerKeyUnreadable)?;
    let mut buffer = vec![0_u8; ML_DSA_65_PUBLIC_KEY_BYTES];
    let raw = key
        .raw_public_key(&mut buffer)
        .map_err(|_| PinVerdict::PeerKeyUnreadable)?;
    Ok(raw.to_vec())
}

/// The leaf's raw key from quiche's copy of the peer certificate.
fn leaf_raw_public_key(leaf_der: Option<&[u8]>) -> Result<Vec<u8>, PinVerdict> {
    let leaf = X509::from_der(leaf_der.ok_or(PinVerdict::NoPeerCertificate)?)
        .map_err(|_| PinVerdict::PeerKeyUnreadable)?;
    raw_public_key_of(&leaf)
}

/// One dial's pin: the key the far end must show, and the verdicts the
/// verify callback recorded.
pub struct PinVerifierHook {
    pinned_public_key: [u8; ML_DSA_65_PUBLIC_KEY_BYTES],
    verdicts: Arc<Mutex<Vec<PinVerdict>>>,
}

impl PinVerifierHook {
    pub fn new(pin: &PeerIdentity) -> Self {
        Self {
            pinned_public_key: *pin.public_key(),
            verdicts: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Every verdict the callback has recorded, in order.
    pub fn verdicts(&self) -> Vec<PinVerdict> {
        self.verdicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ConnectionHook for PinVerifierHook {
    fn create_custom_ssl_context_builder(
        &self,
        _unread_paths: TlsCertificatePaths<'_>,
    ) -> Option<SslContextBuilder> {
        let mut builder = SslContextBuilder::new(SslMethod::tls()).ok()?;
        builder
            .set_verify_algorithm_prefs(&[SslSignatureAlgorithm::ML_DSA_65])
            .ok()?;
        let pinned = self.pinned_public_key;
        let verdicts = self.verdicts.clone();
        builder.set_custom_verify_callback(SslVerifyMode::PEER, move |ssl: &mut SslRef| {
            let verdict = match ssl.peer_certificate() {
                None => PinVerdict::NoPeerCertificate,
                Some(leaf) => match raw_public_key_of(&leaf) {
                    Ok(presented) if presented.as_slice() == pinned.as_slice() => {
                        PinVerdict::Matched
                    }
                    Ok(presented) => PinVerdict::PinMismatch {
                        presented: key_digest(&presented),
                    },
                    Err(verdict) => verdict,
                },
            };
            let matched = verdict == PinVerdict::Matched;
            verdicts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(verdict);
            if matched {
                Ok(())
            } else {
                Err(SslVerifyError::Invalid(SslAlert::BAD_CERTIFICATE))
            }
        });
        Some(builder)
    }
}

/// Why nothing may be presented on a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresentationRefusal {
    HandshakeNotComplete,
    InEarlyData,
    ResumedWithoutCertificateVerify,
    SignatureSchemeNotMlDsa65,
    LeafKeyDiffersFromPin,
    NotCurrent(PeerIdentityNotCurrent),
}

/// What the completed handshake showed when the gate passed, read from the
/// connection's own TLS state: each field is what the gate checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandshakeProof {
    pub tls_version: String,
    pub established: bool,
    pub in_early_data: bool,
    pub session_reused: bool,
    /// The far end signed its TLS 1.3 `CertificateVerify` with ML-DSA-65
    /// (`0x0905`); the gate passes only then.
    pub certificate_verify_ml_dsa_65: bool,
    /// The negotiated key exchange group's code point.
    pub key_exchange_group: Option<u16>,
    /// The leaf's raw key, which the gate found equal to the pin.
    pub leaf_key: KeyDigest,
    /// The generation of the pinned record the far end proved, and the
    /// directory's current generation for the machine when it did.
    pub pinned_generation: u64,
    pub current_generation: u64,
}

/// The post-handshake gate, read from this connection's own TLS state.
pub fn verify_post_handshake_presentation_gate(
    connection: &mut QuicheConnection,
    pin: &PeerIdentity,
    directory: &PeerDirectory,
    now_unix_ms: u64,
) -> Result<HandshakeProof, PresentationRefusal> {
    // Early data first: a client in 0-RTT is also never established.
    let in_early_data = connection.is_in_early_data();
    if in_early_data {
        return Err(PresentationRefusal::InEarlyData);
    }
    let established = connection.is_established();
    if !established {
        return Err(PresentationRefusal::HandshakeNotComplete);
    }
    let leaf_key = leaf_raw_public_key(connection.peer_cert()).ok();
    let ssl: &mut SslRef = connection.as_mut();
    let session_reused = ssl.session_reused();
    if session_reused {
        return Err(PresentationRefusal::ResumedWithoutCertificateVerify);
    }
    let certificate_verify_ml_dsa_65 =
        ssl.peer_signature_algorithm() == Some(SslSignatureAlgorithm::ML_DSA_65);
    if !certificate_verify_ml_dsa_65 {
        return Err(PresentationRefusal::SignatureSchemeNotMlDsa65);
    }
    let Some(leaf_key) = leaf_key.filter(|key| key.as_slice() == pin.public_key().as_slice())
    else {
        return Err(PresentationRefusal::LeafKeyDiffersFromPin);
    };
    directory
        .check_current(pin, now_unix_ms)
        .map_err(PresentationRefusal::NotCurrent)?;
    let machine_id = pin.machine_id();
    let current_generation = match directory.machine(machine_id) {
        Some(MachineFeedState::Ready(current)) => current.generation(),
        _ => {
            return Err(PresentationRefusal::NotCurrent(
                PeerIdentityNotCurrent::MachineSyncing { machine_id },
            ));
        }
    };
    Ok(HandshakeProof {
        tls_version: ssl.version_str().to_owned(),
        established,
        in_early_data,
        session_reused,
        certificate_verify_ml_dsa_65,
        key_exchange_group: ssl.curve(),
        leaf_key: key_digest(&leaf_key),
        pinned_generation: pin.generation(),
        current_generation,
    })
}

/// The pin and directory one introduced connection is gated on.
#[derive(Clone)]
pub struct IntroductionGate {
    pub pin: PeerIdentity,
    pub directory: PeerDirectory,
}

impl IntroductionGate {
    pub fn check(
        &self,
        connection: &mut QuicheConnection,
        now_unix_ms: u64,
    ) -> Result<HandshakeProof, PresentationRefusal> {
        verify_post_handshake_presentation_gate(connection, &self.pin, &self.directory, now_unix_ms)
    }
}
