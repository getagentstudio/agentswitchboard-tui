//! Why starting an end, or dialling the far one, failed. Every module that
//! makes or dials a peer names its failure here, below the peers themselves.

use agentstudio_link_core::PeerIdentityNotCurrent;

/// What the verify callback found in the far end's certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinVerdict {
    Matched,
    /// The far end showed another key, named here; the handshake was
    /// refused with `BAD_CERTIFICATE`.
    PinMismatch {
        presented: [u8; 32],
    },
    NoPeerCertificate,
    PeerKeyUnreadable,
}

#[derive(Debug, thiserror::Error)]
pub enum PeerError {
    #[error("TLS identity: {0}")]
    Identity(String),
    #[error("socket: {0}")]
    Io(#[from] std::io::Error),
    #[error("QUIC: {0}")]
    Quic(String),
    #[error("the gateway may not dial now (the old connection is not closed)")]
    DialRefused,
    /// Not dialled: Central's directory gives no current record for the
    /// machine. No socket was opened.
    #[error("peer identity not current: {0}")]
    IdentityNotCurrent(PeerIdentityNotCurrent),
    /// The far end did not prove the pinned key; the handshake was refused.
    #[error("handshake refused ({verdicts:?}): {error}")]
    HandshakeRefused {
        verdicts: Vec<PinVerdict>,
        error: String,
    },
}

impl From<boring::error::ErrorStack> for PeerError {
    fn from(error: boring::error::ErrorStack) -> Self {
        Self::Identity(error.to_string())
    }
}
