//! A test-only QUIC client that writes exactly the bytes a case scripts:
//! what an honest gateway never sends (a page or follow stream opened
//! before any ticket, a ticket one byte over its limit, a ticket on the
//! wrong stream). It dials through the same pin hook as the gateway, so the
//! daemon it reaches proved its key, and it records every byte the daemon
//! sends back, per stream.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentstudio_link_core::PeerIdentity;
use agentstudio_link_quiche::{PinVerifierHook, WindowProfile, link_quic_settings};
use agentstudio_link_wire::{
    ApplicationTag, CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, FollowRequest,
    FollowStart, LinkFrame, LinkFrameDecoder, LinkMessage, StreamHeader, StreamKind,
    WorkspaceTicketBytes, encode_link_frame,
};
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_quiche::metrics::Metrics;
use tokio_quiche::quic::{HandshakeInfo, QuicheConnection, connect_with_config};
use tokio_quiche::settings::{CertificateKind, Hooks, TlsCertificatePaths};
use tokio_quiche::socket::Socket;
use tokio_quiche::{ApplicationOverQuic, ConnectionParams, QuicResult};

use crate::v15_scene::{newest_page, screen, session};

/// The connection number the raw client names in every frame.
pub const RAW_CONNECTION: ConnectionNumber = ConnectionNumber(1);
/// The client's control stream and the streams it opens after it.
pub const CONTROL_STREAM: u64 = 0;
pub const PAGE_STREAM: u64 = 4;
pub const FOLLOW_STREAM: u64 = 8;
pub const SECOND_PAGE_STREAM: u64 = 12;

pub fn frame_bytes(message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: CURRENT_WIRE_VERSION,
        connection: RAW_CONNECTION,
        message,
    })
    .unwrap()
}

pub fn stream_open(kind: StreamKind) -> Vec<u8> {
    frame_bytes(LinkMessage::StreamOpen(StreamHeader {
        application: ApplicationTag::Sessions,
        kind,
    }))
}

/// One scripted write: a stream, its bytes, and whether to finish it.
pub struct RawWrite {
    pub stream: u64,
    pub bytes: Vec<u8>,
    pub fin: bool,
}

/// The control stream's opening and hello.
pub fn control_hello() -> RawWrite {
    RawWrite {
        stream: CONTROL_STREAM,
        bytes: [
            stream_open(StreamKind::Control),
            frame_bytes(LinkMessage::Hello),
        ]
        .concat(),
        fin: false,
    }
}

/// A page stream of `s-granted` opened, with its request, on `stream`.
pub fn page_read(stream: u64, request: u64) -> RawWrite {
    RawWrite {
        stream,
        bytes: [
            stream_open(StreamKind::Page),
            frame_bytes(LinkMessage::PageRequest(newest_page(request, "s-granted"))),
        ]
        .concat(),
        fin: true,
    }
}

/// A follow stream of `s-granted` opened, with its request.
pub fn follow_read() -> RawWrite {
    RawWrite {
        stream: FOLLOW_STREAM,
        bytes: [
            stream_open(StreamKind::LiveFollow),
            frame_bytes(LinkMessage::FollowRequest(FollowRequest {
                session: session("s-granted"),
                start: FollowStart::After {
                    position: EventNumber(0),
                },
                focus: screen("s-granted"),
            })),
        ]
        .concat(),
        fin: true,
    }
}

/// A ticket presented on the control stream.
pub fn present(ticket: WorkspaceTicketBytes) -> RawWrite {
    RawWrite {
        stream: CONTROL_STREAM,
        bytes: frame_bytes(LinkMessage::PresentWorkspaceTicket(ticket)),
        fin: false,
    }
}

/// Writes sent once `after.0` carries at least `after.1` whole frames from
/// the daemon (`None`: at the handshake), after every earlier phase.
pub struct RawPhase {
    pub after: Option<(u64, usize)>,
    pub writes: Vec<RawWrite>,
}

/// Whole frames in `bytes`, however the stream ended.
fn frame_count(bytes: &[u8]) -> usize {
    LinkFrameDecoder::new()
        .feed(bytes)
        .map_or(0, |frames| frames.len())
}

/// Every byte the daemon sent, per stream; each arrival rings `arrived`.
pub struct RawReplies {
    received: Arc<Mutex<BTreeMap<u64, Vec<u8>>>>,
    arrived: watch::Receiver<u64>,
}

impl RawReplies {
    /// The frames the daemon sent on `stream` so far.
    pub fn frames(&self, stream: u64) -> Vec<LinkMessage> {
        let bytes = lock(&self.received)
            .get(&stream)
            .cloned()
            .unwrap_or_default();
        LinkFrameDecoder::new()
            .feed(&bytes)
            .unwrap()
            .into_iter()
            .map(|frame| frame.message)
            .collect()
    }

    /// Waits until `stream` carries a frame `pick` accepts.
    pub async fn wait_for(&mut self, stream: u64, pick: impl Fn(&LinkMessage) -> bool) {
        while !self.frames(stream).iter().any(&pick) {
            self.arrived.changed().await.unwrap();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct RawClientApp {
    phases: VecDeque<RawPhase>,
    /// Writes taken but not yet wholly sent.
    pending: VecDeque<RawWrite>,
    received: Arc<Mutex<BTreeMap<u64, Vec<u8>>>>,
    arrived: watch::Sender<u64>,
    established: bool,
}

impl RawClientApp {
    /// Takes every phase whose trigger has come, in order.
    fn take_due_phases(&mut self) {
        while let Some(phase) = self.phases.front() {
            let due = phase.after.is_none_or(|(stream, frames)| {
                lock(&self.received)
                    .get(&stream)
                    .is_some_and(|bytes| frame_count(bytes) >= frames)
            });
            if !due {
                return;
            }
            if let Some(phase) = self.phases.pop_front() {
                self.pending.extend(phase.writes);
            }
        }
    }

    /// Sends what is still unsent, in order, as far as the congestion and
    /// flow windows take it; the rest waits for the next turn.
    fn flush(&mut self, connection: &mut QuicheConnection) -> QuicResult<()> {
        self.take_due_phases();
        while let Some(write) = self.pending.front_mut() {
            let sent = match connection.stream_send(write.stream, &write.bytes, write.fin) {
                Ok(sent) => sent,
                Err(tokio_quiche::quiche::Error::Done) => 0,
                Err(error) => return Err(error.into()),
            };
            write.bytes.drain(..sent);
            if !write.bytes.is_empty() || sent == 0 {
                return Ok(());
            }
            self.pending.pop_front();
        }
        Ok(())
    }
}

impl ApplicationOverQuic for RawClientApp {
    fn on_conn_established(
        &mut self,
        connection: &mut QuicheConnection,
        _handshake: &HandshakeInfo,
    ) -> QuicResult<()> {
        self.established = true;
        self.flush(connection)
    }

    fn should_act(&self) -> bool {
        self.established
    }

    async fn wait_for_data(&mut self, _connection: &mut QuicheConnection) -> QuicResult<()> {
        std::future::pending::<()>().await;
        Ok(())
    }

    fn process_reads(&mut self, connection: &mut QuicheConnection) -> QuicResult<()> {
        let mut buffer = vec![0_u8; 64 * 1024];
        let readable: Vec<u64> = connection.readable().collect();
        for stream in readable {
            while let Ok((len, fin)) = connection.stream_recv(stream, &mut buffer) {
                lock(&self.received)
                    .entry(stream)
                    .or_default()
                    .extend_from_slice(buffer.get(..len).unwrap_or_default());
                if fin || len == 0 {
                    break;
                }
            }
        }
        self.arrived.send_modify(|count| *count += 1);
        Ok(())
    }

    fn process_writes(&mut self, connection: &mut QuicheConnection) -> QuicResult<()> {
        self.flush(connection)
    }

    fn on_conn_close<M: Metrics>(
        &mut self,
        _connection: &mut QuicheConnection,
        _metrics: &M,
        _result: &QuicResult<()>,
    ) {
        self.arrived.send_modify(|count| *count += 1);
    }
}

/// Dials `pin`'s address through the pin hook and runs `phases`.
pub async fn raw_connect(pin: &PeerIdentity, phases: Vec<RawPhase>) -> RawReplies {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(pin.address()).await.unwrap();
    let socket: Socket<_, _> = Socket::try_from(socket).unwrap();
    let params = ConnectionParams::new_client(
        link_quic_settings(
            WindowProfile::Narrow,
            agentstudio_link_quiche::LinkEndpointRole::GatewayDialer,
        ),
        Some(TlsCertificatePaths {
            cert: "/nonexistent-ram-only-tls-identity",
            private_key: "/nonexistent-ram-only-tls-identity",
            kind: CertificateKind::X509,
        }),
        Hooks {
            connection_hook: Some(Arc::new(PinVerifierHook::new(pin).unwrap())),
        },
    );
    let received = Arc::new(Mutex::new(BTreeMap::new()));
    let (arrived, arrivals) = watch::channel(0);
    let app = RawClientApp {
        phases: phases.into(),
        pending: VecDeque::new(),
        received: received.clone(),
        arrived,
        established: false,
    };
    connect_with_config(socket, None, &params, app)
        .await
        .unwrap();
    RawReplies {
        received,
        arrived: arrivals,
    }
}
