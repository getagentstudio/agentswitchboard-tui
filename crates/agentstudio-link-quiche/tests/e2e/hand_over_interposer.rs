//! A daemon listener for V15's release interleaving: the stock daemon side
//! on stock tokio-quiche, with one seam between the link and its transport.
//!
//! Once armed, the first time the daemon asks for room on a data stream and
//! the transport has some, the case's authority change commits right there:
//! after that turn's release sweep, before that turn's writes are handed to
//! the transport. From then on every byte the transport takes on that stream
//! is kept, so the case reads what left after the commit at the transport
//! boundary itself, not from the daemon's own counters.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentstudio_link_core::LinkInstant;
use agentstudio_link_quiche::link_transport::first_local_bidi_stream;
use agentstudio_link_quiche::{
    DaemonAuthority, DaemonHandle, DaemonSide, HandshakeProof, LinkClock, LinkQuicApp, LinkSide,
    LinkTransport, PresentationRefusal, TlsIdentityFiles, TransportError, WindowProfile,
    link_quic_settings,
};
use futures_util::StreamExt;
use tokio::net::UdpSocket;
use tokio_quiche::metrics::DefaultMetrics;
use tokio_quiche::settings::{CertificateKind, Hooks, TlsCertificatePaths};
use tokio_quiche::{ConnectionParams, listen};

/// The gateway's control stream: the first stream it opens.
const CONTROL_STREAM: u64 = first_local_bidi_stream(false);

type Commit = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct InterposerState {
    armed: Option<Commit>,
    committed_on: Option<u64>,
    taken_after_commit: Vec<u8>,
}

/// The seam's switch and its record, shared with every connection.
#[derive(Clone, Default)]
pub struct HandOverInterposer {
    state: Arc<Mutex<InterposerState>>,
}

fn lock(state: &Mutex<InterposerState>) -> MutexGuard<'_, InterposerState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HandOverInterposer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The next hand-over with room on a data stream first runs `commit`.
    pub fn arm(&self, commit: impl FnOnce() + Send + 'static) {
        lock(&self.state).armed = Some(Box::new(commit));
    }

    /// The data stream whose hand-over ran the commit, once it ran.
    pub fn committed_on(&self) -> Option<u64> {
        lock(&self.state).committed_on
    }

    /// Every byte the transport took on that stream after the commit.
    pub fn taken_after_commit(&self) -> Vec<u8> {
        lock(&self.state).taken_after_commit.clone()
    }

    fn room_on(&self, stream_id: u64, room: &Result<usize, TransportError>) {
        if stream_id == CONTROL_STREAM || !matches!(room, Ok(free) if *free > 0) {
            return;
        }
        let commit = lock(&self.state).armed.take();
        if let Some(commit) = commit {
            commit();
            lock(&self.state).committed_on = Some(stream_id);
        }
    }

    fn taken(&self, stream_id: u64, bytes: &[u8], sent: &Result<usize, TransportError>) {
        let mut state = lock(&self.state);
        if let (Some(committed), Ok(taken)) = (state.committed_on, sent)
            && committed == stream_id
        {
            state
                .taken_after_commit
                .extend_from_slice(bytes.get(..*taken).unwrap_or(bytes));
        }
    }
}

/// The daemon's transport as the link sees it, through the seam.
struct InterposedTransport<'transport> {
    inner: &'transport mut dyn LinkTransport,
    interposer: &'transport HandOverInterposer,
}

impl LinkTransport for InterposedTransport<'_> {
    fn is_server(&self) -> bool {
        self.inner.is_server()
    }

    fn peer_streams_left(&self) -> u64 {
        self.inner.peer_streams_left()
    }

    fn stream_send(
        &mut self,
        stream_id: u64,
        bytes: &[u8],
        fin: bool,
    ) -> Result<usize, TransportError> {
        let sent = self.inner.stream_send(stream_id, bytes, fin);
        self.interposer.taken(stream_id, bytes, &sent);
        sent
    }

    fn stream_recv(
        &mut self,
        stream_id: u64,
        out: &mut [u8],
    ) -> Result<(usize, bool), TransportError> {
        self.inner.stream_recv(stream_id, out)
    }

    fn readable(&mut self) -> Vec<u64> {
        self.inner.readable()
    }

    fn stream_capacity(&mut self, stream_id: u64) -> Result<usize, TransportError> {
        let room = self.inner.stream_capacity(stream_id);
        self.interposer.room_on(stream_id, &room);
        room
    }

    fn set_urgency(&mut self, stream_id: u64, urgency: u8) {
        self.inner.set_urgency(stream_id, urgency);
    }

    fn shutdown_read(&mut self, stream_id: u64) {
        self.inner.shutdown_read(stream_id);
    }

    fn reset_write(&mut self, stream_id: u64) {
        self.inner.reset_write(stream_id);
    }

    fn stream_gone(&self, stream_id: u64) -> bool {
        self.inner.stream_gone(stream_id)
    }
}

/// The stock daemon side, every transport call going through the seam.
struct InterposedSide {
    inner: DaemonSide,
    interposer: HandOverInterposer,
}

impl LinkSide for InterposedSide {
    fn on_established(&mut self, transport: &mut dyn LinkTransport) {
        self.inner.on_established(&mut InterposedTransport {
            inner: transport,
            interposer: &self.interposer,
        });
    }

    fn on_packets(&mut self, transport: &mut dyn LinkTransport) {
        self.inner.on_packets(&mut InterposedTransport {
            inner: transport,
            interposer: &self.interposer,
        });
    }

    fn on_turn(&mut self, transport: &mut dyn LinkTransport, local_wake: bool) {
        self.inner.on_turn(
            &mut InterposedTransport {
                inner: transport,
                interposer: &self.interposer,
            },
            local_wake,
        );
    }

    fn on_closed(&mut self) {
        self.inner.on_closed();
    }

    fn next_wake_at(&self) -> Option<LinkInstant> {
        self.inner.next_wake_at()
    }

    fn wanted(&self) -> bool {
        self.inner.wanted()
    }

    fn close_request(&self) -> Option<u64> {
        self.inner.close_request()
    }

    fn on_introduced(&mut self, proof: HandshakeProof) {
        self.inner.on_introduced(proof);
    }

    fn on_introduction_refused(&mut self, refusal: PresentationRefusal) {
        self.inner.on_introduction_refused(refusal);
    }

    fn on_peer_closed(&mut self, application_code: u64) {
        self.inner.on_peer_closed(application_code);
    }
}

/// Serves `handle` on loopback exactly as `start_daemon` does, each accepted
/// connection's side behind the seam and woken by `authority`'s changes.
pub async fn start_interposed_daemon(
    handle: DaemonHandle,
    identity: &TlsIdentityFiles,
    clock: Arc<dyn LinkClock>,
    authority: DaemonAuthority,
    interposer: &HandOverInterposer,
) -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let local_addr = socket.local_addr().unwrap();
    let certificate = identity.certificate.to_string_lossy().into_owned();
    let private_key = identity.private_key.to_string_lossy().into_owned();
    let params = ConnectionParams::new_server(
        link_quic_settings(WindowProfile::Narrow),
        TlsCertificatePaths {
            cert: &certificate,
            private_key: &private_key,
            kind: CertificateKind::X509,
        },
        Hooks::default(),
    );
    let mut accepted = listen([socket], params, DefaultMetrics)
        .unwrap()
        .pop()
        .unwrap();
    let interposer = interposer.clone();
    tokio::spawn(async move {
        while let Some(connection) = accepted.next().await {
            let Ok(connection) = connection else {
                continue;
            };
            let (inner, wake) = handle.side();
            let side = InterposedSide {
                inner,
                interposer: interposer.clone(),
            };
            let app = LinkQuicApp::new(side, wake, clock.clone())
                .with_authority_wake(authority.subscribe());
            let _running = connection.start(app);
        }
    });
    local_addr
}
