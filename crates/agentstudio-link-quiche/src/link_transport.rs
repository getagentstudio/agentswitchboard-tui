//! The one transport seam both link sides are written against (G03-3).
//!
//! It has the shape of quiche's stream interface, so the gateway and daemon
//! sides run unchanged on stock tokio-quiche (`quiche_app`) and on the
//! simulated network of V6, which replaces only the transport (D17).

/// Why a transport call did not do what was asked.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// Nothing to read, or no room to write, right now.
    #[error("nothing to do now")]
    Done,
    /// The peer asked us to stop sending on this stream.
    #[error("stream stopped by the peer")]
    Stopped,
    /// The peer reset this stream.
    #[error("stream reset by the peer")]
    Reset,
    /// Any other transport failure; the connection is treated as lost.
    #[error("transport failure: {0}")]
    Failed(String),
}

/// One connection's streams, as both link sides use them.
pub trait LinkTransport {
    /// True for the side that accepted the connection (the daemon).
    fn is_server(&self) -> bool;

    /// How many more bidirectional streams the peer lets us open now.
    fn peer_streams_left(&self) -> u64;

    /// Sends bytes; returns how many were taken. `fin` ends the write half
    /// once every byte is taken.
    fn stream_send(
        &mut self,
        stream_id: u64,
        bytes: &[u8],
        fin: bool,
    ) -> Result<usize, TransportError>;

    /// Reads bytes; returns how many and whether the peer finished.
    fn stream_recv(
        &mut self,
        stream_id: u64,
        out: &mut [u8],
    ) -> Result<(usize, bool), TransportError>;

    /// Streams with bytes (or a finish, or a reset) ready to read.
    fn readable(&mut self) -> Vec<u64>;

    /// Room to write on a stream now, or why there is none.
    fn stream_capacity(&mut self, stream_id: u64) -> Result<usize, TransportError>;

    /// Sets the send urgency of a stream (0 is most urgent).
    fn set_urgency(&mut self, stream_id: u64, urgency: u8);

    /// Shuts the stream for reading at once: our buffers for it are freed
    /// and the peer is asked to stop sending.
    fn shutdown_read(&mut self, stream_id: u64);

    /// Abandons our write half (a reset).
    fn reset_write(&mut self, stream_id: u64);

    /// True once the stream no longer holds anything on our side.
    fn stream_gone(&self, stream_id: u64) -> bool;
}

/// The first bidirectional stream id a side opens, and the step between its
/// ids (QUIC: client-initiated bidi 0, 4, 8, …; server 1, 5, 9, …).
pub const fn first_local_bidi_stream(is_server: bool) -> u64 {
    if is_server { 1 } else { 0 }
}

pub const BIDI_STREAM_STEP: u64 = 4;
