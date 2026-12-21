use crate::PeerIdentityNotCurrent;
/// Existing link verdict identifier retained as D130 compatibility debt.
/// The SHA-256 of a raw public key: how a key is named in verdicts and
/// proofs without carrying all 1,952 bytes.
pub type KeyDigest = [u8; 32];

/// Why nothing may be presented on a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresentationRefusal {
    TlsVersionNot1_3,
    KeyExchangeNotX25519MlKem768,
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
    pub tls_1_3: bool,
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
    /// directory's current generation for the machine when it did, read in
    /// the same check that proved the current record is the pin.
    pub pinned_generation: u64,
    pub current_generation: u64,
}
