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
use agentstudio_link_wire::wire_limits::IDENTITY_NOT_CURRENT_CLOSE_CODE;
use tokio::sync::watch;
use tokio_quiche::metrics::Metrics;
use tokio_quiche::quic::{HandshakeInfo, QuicheConnection};
use tokio_quiche::quiche;
use tokio_quiche::{ApplicationOverQuic, QuicResult};

use crate::link_clock::LinkClock;
use crate::link_transport::{LinkTransport, TransportError};
use crate::tls_pin_hook::{HandshakeProof, IntroductionGate, PresentationRefusal};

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
    /// An application close code the side asks the connection to close
    /// with now (identity not current, R40).
    fn close_request(&self) -> Option<u64> {
        None
    }
    /// The introduction gate passed: the far end proved the pinned key.
    fn on_introduced(&mut self, _proof: HandshakeProof) {}
    /// The introduction gate refused the connection; it is closed unused.
    fn on_introduction_refused(&mut self, _refusal: PresentationRefusal) {}
    /// The peer closed with an application close code.
    fn on_peer_closed(&mut self, _application_code: u64) {}
}

/// The stock tokio-quiche application for one connection of one side.
pub struct LinkQuicApp<S> {
    side: S,
    wake: watch::Receiver<u64>,
    /// A second wake: the directory feed (gateway) or the ticket authority
    /// (daemon) changed, and the side must recheck what it may release.
    authority_wake: Option<watch::Receiver<u64>>,
    /// The introduced gateway's post-handshake gate.
    gate: Option<IntroductionGate>,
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
            authority_wake: None,
            gate: None,
            clock,
            established: false,
            woken_locally: false,
            last_packet_in: now,
            last_keepalive: now,
        }
    }

    /// Also wakes the side whenever `authority_wake` changes.
    pub fn with_authority_wake(mut self, authority_wake: watch::Receiver<u64>) -> Self {
        self.authority_wake = Some(authority_wake);
        self
    }

    /// Runs `gate` once the handshake completes, before the side sends
    /// anything; a refused connection is closed unused.
    pub fn with_introduction_gate(mut self, gate: IntroductionGate) -> Self {
        self.gate = Some(gate);
        self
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
        if let Some(gate) = &self.gate {
            match gate.check(connection, self.clock.now_unix_ms()) {
                Ok(proof) => self.side.on_introduced(proof),
                Err(refusal) => {
                    let code = match refusal {
                        PresentationRefusal::NotCurrent(_) => IDENTITY_NOT_CURRENT_CLOSE_CODE,
                        _ => 0,
                    };
                    self.side.on_introduction_refused(refusal);
                    let _ = connection.close(true, code, b"introduction refused");
                    return Ok(());
                }
            }
        }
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
        let authority_wake = self.authority_wake.as_mut();
        let authority = async move {
            if let Some(wake) = authority_wake
                && wake.changed().await.is_ok()
            {
                return;
            }
            // No authority, or a dropped one: it never changes again.
            std::future::pending::<()>().await;
        };
        tokio::select! {
            changed = self.wake.changed() => {
                if changed.is_err() {
                    return Err("link side controller dropped".into());
                }
            }
            () = authority => {}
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
        if let Some(code) = self.side.close_request()
            && !connection.is_closed()
        {
            let _ = connection.close(true, code, b"identity not current");
        } else if !self.side.wanted() && !connection.is_closed() {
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
        connection: &mut QuicheConnection,
        _metrics: &M,
        _result: &QuicResult<()>,
    ) {
        if let Some(error) = connection.peer_error()
            && error.is_app
        {
            self.side.on_peer_closed(error.error_code);
        }
        self.side.on_closed();
    }
}
