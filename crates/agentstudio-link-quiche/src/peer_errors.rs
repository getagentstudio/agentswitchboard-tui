//! Why starting an end, or dialling the far one, failed. Every module that
//! makes or dials a peer names its failure here, below the peers themselves.

use agentstudio_link_core::PeerIdentityNotCurrent;

use crate::tls_pin_hook::PinVerdict;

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
