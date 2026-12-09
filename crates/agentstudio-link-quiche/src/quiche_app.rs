//! The binding to stock tokio-quiche (D2, D3): one `ApplicationOverQuic`
//! for either link side, using only tokio-quiche's public interface.
//!
//! tokio-quiche calls `process_reads` only when packets arrived
//! (`connection_stage.rs:104-119`). The link's own wake (A11) is
//! `wait_for_data`: it resolves on a local event (a command, room returning)
//! or the earliest machine deadline, and the worker then runs
//! `process_writes` with no packet; the side reads there too, so a stalled
//! page resumes without waiting for the peer.
//!
//! The binding's own schedule (the idle turn, the keepalive after quiet,
//! the wait for the next deadline) is read from and waited on through the
//! link's injected clock; quiche's own transport timers stay quiche's.

use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use tokio::sync::watch;
use tokio_quiche::metrics::Metrics;
use tokio_quiche::quic::{HandshakeInfo, QuicheConnection};
use tokio_quiche::quiche;
use tokio_quiche::{ApplicationOverQuic, QuicResult};

use crate::link_clock::LinkClock;
use crate::link_transport::{LinkTransport, TransportError};

/// `LinkTransport` over one quiche connection.
pub struct QuicheTransport<'connection> {
    connection: &'connection mut QuicheConnection,
}

impl<'connection> QuicheTransport<'connection> {
    pub fn new(connection: &'connection mut QuicheConnection) -> Self {
        Self { connection }
    }
}

fn transport_error(error: quiche::Error) -> TransportError {
    match error {
        quiche::Error::Done => TransportError::Done,
        quiche::Error::StreamStopped(_) => TransportError::Stopped,
        quiche::Error::StreamReset(_) => TransportError::Reset,
        other => TransportError::Failed(other.to_string()),
    }
}

impl LinkTransport for QuicheTransport<'_> {
    fn is_server(&self) -> bool {
        self.connection.is_server()
    }

    fn peer_streams_left(&self) -> u64 {
        self.connection.peer_streams_left_bidi()
    }

    fn stream_send(
        &mut self,
        stream_id: u64,
        bytes: &[u8],
        fin: bool,
    ) -> Result<usize, TransportError> {
        self.connection
            .stream_send(stream_id, bytes, fin)
            .map_err(transport_error)
    }

    fn stream_recv(
        &mut self,
        stream_id: u64,
        out: &mut [u8],
    ) -> Result<(usize, bool), TransportError> {
        self.connection
            .stream_recv(stream_id, out)
            .map_err(transport_error)
    }

    fn readable(&mut self) -> Vec<u64> {
        self.connection.readable().collect()
    }

    fn stream_capacity(&mut self, stream_id: u64) -> Result<usize, TransportError> {
        self.connection
            .stream_capacity(stream_id)
            .map_err(transport_error)
    }

    fn set_urgency(&mut self, stream_id: u64, urgency: u8) {
        // A stream that already finished cannot be re-prioritised; nothing
        // is lost.
        let _ = self.connection.stream_priority(stream_id, urgency, true);
    }

    fn shutdown_read(&mut self, stream_id: u64) {
        let _ = self
            .connection
            .stream_shutdown(stream_id, quiche::Shutdown::Read, 0);
    }

    fn reset_write(&mut self, stream_id: u64) {
        let _ = self
            .connection
            .stream_shutdown(stream_id, quiche::Shutdown::Write, 0);
    }

    fn stream_gone(&self, stream_id: u64) -> bool {
        self.connection.stream_finished(stream_id)
    }
}

/// One link side, as the binding drives it.
pub trait LinkSide: Send + 'static {
    fn on_established(&mut self, transport: &mut dyn LinkTransport);
    /// Packets arrived.
    fn on_packets(&mut self, transport: &mut dyn LinkTransport);
    /// A write turn; `local_wake` is true when no packet caused it.
    fn on_turn(&mut self, transport: &mut dyn LinkTransport, local_wake: bool);
    fn on_closed(&mut self);
    /// When, on the link's clock, the side next needs a turn with no packet
    /// and no command.
    fn next_wake_at(&self) -> Option<LinkInstant>;
    /// False once the side has retired this connection; it is then closed.
    fn wanted(&self) -> bool {
        true
    }
}

/// The stock tokio-quiche application for one connection of one side.
pub struct LinkQuicApp<S> {
    side: S,
    wake: watch::Receiver<u64>,
    clock: Arc<dyn LinkClock>,
    established: bool,
    woken_locally: bool,
    last_packet_in: LinkInstant,
    last_keepalive: LinkInstant,
}

/// After this long with no packet in, a side sends a PING, well inside the
/// idle timeout, so a reader that stops reading (both ends quiet, one
/// blocked on flow control) is never mistaken for a lost connection (R7: an
/// idle session sends nothing but keep-alives). It waits for real quiet, so
/// it never stands in for the link's own wake (A11).
const KEEPALIVE_AFTER_QUIET: Duration = Duration::from_secs(4);

/// The longest a quiet side sleeps between turns.
const IDLE_TURN: Duration = Duration::from_millis(200);

impl<S: LinkSide> LinkQuicApp<S> {
    pub fn new(side: S, wake: watch::Receiver<u64>, clock: Arc<dyn LinkClock>) -> Self {
        let now = clock.now();
        Self {
            side,
            wake,
            clock,
            established: false,
            woken_locally: false,
            last_packet_in: now,
            last_keepalive: now,
        }
    }

    /// True once the link's clock is `KEEPALIVE_AFTER_QUIET` past `since`.
    fn quiet_since(&self, since: LinkInstant) -> bool {
        self.clock
            .now()
            .has_reached(since.after(KEEPALIVE_AFTER_QUIET))
    }
}

impl<S: LinkSide> ApplicationOverQuic for LinkQuicApp<S> {
    fn on_conn_established(
        &mut self,
        connection: &mut QuicheConnection,
        _handshake: &HandshakeInfo,
    ) -> QuicResult<()> {
        self.established = true;
        self.side
            .on_established(&mut QuicheTransport::new(connection));
        Ok(())
    }

    fn should_act(&self) -> bool {
        self.established
    }

    async fn wait_for_data(&mut self, _connection: &mut QuicheConnection) -> QuicResult<()> {
        let idle_turn_at = self.clock.now().after(IDLE_TURN);
        let deadline = self
            .side
            .next_wake_at()
            .map_or(idle_turn_at, |at| at.min(idle_turn_at));
        let sleep = self.clock.sleep_until(deadline);
        tokio::select! {
            changed = self.wake.changed() => {
                if changed.is_err() {
                    return Err("link side controller dropped".into());
                }
            }
            () = sleep => {}
        }
        self.woken_locally = true;
        Ok(())
    }

    fn process_reads(&mut self, connection: &mut QuicheConnection) -> QuicResult<()> {
        self.last_packet_in = self.clock.now();
        self.side.on_packets(&mut QuicheTransport::new(connection));
        Ok(())
    }

    fn process_writes(&mut self, connection: &mut QuicheConnection) -> QuicResult<()> {
        let local_wake = std::mem::take(&mut self.woken_locally);
        self.side
            .on_turn(&mut QuicheTransport::new(connection), local_wake);
        if !self.side.wanted() && !connection.is_closed() {
            // The old connection is closed before the next one is used (M5).
            let _ = connection.close(true, 0, b"retired");
        } else if self.quiet_since(self.last_packet_in) && self.quiet_since(self.last_keepalive) {
            self.last_keepalive = self.clock.now();
            let _ = connection.send_ack_eliciting();
        }
        Ok(())
    }

    fn on_conn_close<M: Metrics>(
        &mut self,
        _connection: &mut QuicheConnection,
        _metrics: &M,
        _result: &QuicResult<()>,
    ) {
        self.side.on_closed();
    }
}
