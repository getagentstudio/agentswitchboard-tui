//! The harness the queue tests drive the real `GatewayLink` with, turn by
//! turn and without a network: one `MuxTransport` per connection stands in
//! for QUIC, the test writes what the daemon would send, and a hand-set
//! clock replaces Tokio's. Where the shim's own reading matters, the link is
//! driven through the real `GatewayHandle` and its per-connection
//! `GatewaySide`, as a transport binding drives it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agentstudio_link_core::LinkInstant;
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayLink, GatewayOutput, GatewayOutputs, GatewaySide,
    LinkClock, LinkSide, LinkSleep,
};
use agentstudio_link_wire::{
    CURRENT_WIRE_VERSION, ConnectionNumber, LinkFrame, LinkFrameDecoder, LinkMessage, PageEnd,
    RequestId, RouterFrame, encode_link_frame,
};
use futures_util::FutureExt;
use tokio::sync::watch;

use crate::mux_transport::{KIND_DATA, KIND_FIN, KIND_STOP, MuxFrame, MuxTransport};

/// A clock only the test moves.
pub(crate) struct HandSetClock {
    millis: AtomicU64,
}

impl HandSetClock {
    pub(crate) fn starting_at_zero() -> Arc<Self> {
        Arc::new(Self {
            millis: AtomicU64::new(0),
        })
    }

    pub(crate) fn set(&self, millis: u64) {
        self.millis.store(millis, Ordering::SeqCst);
    }
}

impl LinkClock for HandSetClock {
    fn now(&self) -> LinkInstant {
        LinkInstant::from_millis(self.millis.load(Ordering::SeqCst))
    }

    fn now_unix_ms(&self) -> u64 {
        // The direct link reads no UTC: the hand-set reading serves both.
        self.millis.load(Ordering::SeqCst)
    }

    fn sleep_until(&self, _at: LinkInstant) -> LinkSleep {
        // The sans-I/O gateway never waits on time: the test moves the clock
        // and drives each turn itself.
        Box::pin(std::future::pending())
    }
}

/// One connection's transport and every message the gateway sent on it.
pub(crate) struct Connection {
    pub(crate) number: ConnectionNumber,
    pub(crate) transport: MuxTransport,
    decoders: BTreeMap<u64, LinkFrameDecoder>,
    sent: Vec<(u64, LinkMessage)>,
    /// Streams the gateway shut for reading (a stop the daemon would see).
    stopped: BTreeSet<u64>,
}

impl Connection {
    fn new(number: ConnectionNumber) -> Self {
        Self {
            number,
            transport: MuxTransport::new(false),
            decoders: BTreeMap::new(),
            sent: Vec::new(),
            stopped: BTreeSet::new(),
        }
    }

    /// Takes what the gateway wrote since the last look.
    fn collect_sent(&mut self) {
        for frame in self.transport.take_outbound() {
            if frame.kind == KIND_STOP {
                self.stopped.insert(frame.stream_id);
            }
            if frame.kind != KIND_DATA {
                continue;
            }
            let decoder = self.decoders.entry(frame.stream_id).or_default();
            for decoded in decoder.feed(&frame.bytes).unwrap() {
                self.sent.push((frame.stream_id, decoded.message));
            }
        }
    }

    pub(crate) fn control_stream(&mut self) -> u64 {
        self.collect_sent();
        self.sent
            .iter()
            .find(|(_, message)| matches!(message, LinkMessage::Hello))
            .map(|(stream, _)| *stream)
            .expect("the gateway said hello")
    }

    /// The stream each request was asked on.
    pub(crate) fn asked(&mut self) -> BTreeMap<RequestId, u64> {
        self.collect_sent();
        self.sent
            .iter()
            .filter_map(|(stream, message)| match message {
                LinkMessage::PageRequest(request) => Some((request.request_id, *stream)),
                _ => None,
            })
            .collect()
    }

    /// Whether the gateway has shut `stream_id` for reading.
    pub(crate) fn is_stopped(&mut self, stream_id: u64) -> bool {
        self.collect_sent();
        self.stopped.contains(&stream_id)
    }

    /// How many switches the gateway has sent on this connection.
    pub(crate) fn switches_sent(&mut self) -> usize {
        self.collect_sent();
        self.sent
            .iter()
            .filter(|(_, message)| matches!(message, LinkMessage::Switch(_)))
            .count()
    }

    /// The streams the gateway asked follows on, oldest first.
    pub(crate) fn follow_asks(&mut self) -> Vec<u64> {
        self.collect_sent();
        self.sent
            .iter()
            .filter(|(_, message)| matches!(message, LinkMessage::FollowRequest(_)))
            .map(|(stream, _)| *stream)
            .collect()
    }

    /// How many page requests the gateway has sent on this connection.
    pub(crate) fn pages_asked(&mut self) -> usize {
        self.collect_sent();
        self.sent
            .iter()
            .filter(|(_, message)| matches!(message, LinkMessage::PageRequest(_)))
            .count()
    }

    /// Answers `request` as `answer` does, but only on a stream asked for it
    /// after everything already answered: a replay the gateway refused has
    /// no new stream to answer on.
    pub(crate) fn answer_if_asked(&mut self, request: RequestId, items: &[RouterFrame]) {
        self.collect_sent();
        let asks_for_request = self
            .sent
            .iter()
            .filter(|(_, message)| {
                matches!(message, LinkMessage::PageRequest(asked) if asked.request_id == request)
            })
            .count();
        if asks_for_request > 1 {
            self.answer(request, items);
        }
    }

    pub(crate) fn deliver(&mut self, stream_id: u64, bytes: Vec<u8>, fin: bool) {
        self.transport.deliver(MuxFrame {
            stream_id,
            kind: KIND_DATA,
            bytes,
        });
        if fin {
            self.transport.deliver(MuxFrame {
                stream_id,
                kind: KIND_FIN,
                bytes: Vec::new(),
            });
        }
    }

    /// The daemon's whole answer to one request: its items, its ending and
    /// a clean finish.
    pub(crate) fn answer(&mut self, request: RequestId, items: &[RouterFrame]) {
        let stream = self.asked()[&request];
        let mut bytes = Vec::new();
        for item in items {
            bytes.extend(encoded(self.number, LinkMessage::PageItem(item.clone())));
        }
        bytes.extend(encoded(
            self.number,
            LinkMessage::PageEnd(PageEnd::Whole {
                as_of: 1,
                item_count: u32::try_from(items.len()).unwrap(),
            }),
        ));
        self.deliver(stream, bytes, true);
    }
}

pub(crate) fn encoded(connection: ConnectionNumber, message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: CURRENT_WIRE_VERSION,
        connection,
        message,
    })
    .unwrap()
}

pub(crate) fn item(fill: u8, len: usize) -> RouterFrame {
    RouterFrame::new(vec![fill; len]).unwrap()
}

/// Dials, finishes the handshake and has the daemon accept the hello.
pub(crate) fn connect(gateway: &mut GatewayLink) -> Connection {
    let number = gateway.dial().expect("the gateway dials");
    let mut connection = Connection::new(number);
    gateway.established(number, &mut connection.transport);
    gateway.turn(number, &mut connection.transport, false);
    let control = connection.control_stream();
    connection.deliver(control, encoded(number, LinkMessage::HelloAccepted), false);
    step(gateway, &mut connection);
    connection
}

/// The two ways the tests drive a gateway: the bare `GatewayLink`, or the
/// `GatewayHandle` through one connection's `GatewaySide`, as a transport
/// binding does.
pub(crate) trait DrivenGateway {
    fn command(&mut self, command: GatewayCommand);
    fn turn_on(&mut self, connection: &mut Connection);
    fn read_on(&mut self, connection: &mut Connection);
}

impl DrivenGateway for GatewayLink {
    fn command(&mut self, command: GatewayCommand) {
        self.push_command(command);
    }

    fn turn_on(&mut self, connection: &mut Connection) {
        self.turn(connection.number, &mut connection.transport, false);
    }

    fn read_on(&mut self, connection: &mut Connection) {
        self.read(connection.number, &mut connection.transport, true);
    }
}

/// A gateway handle, the side a binding holds for its one connection, and
/// the wake that binding waits on.
pub(crate) struct BoundGateway {
    pub(crate) handle: GatewayHandle,
    pub(crate) side: GatewaySide,
    pub(crate) wake: watch::Receiver<u64>,
}

impl DrivenGateway for BoundGateway {
    fn command(&mut self, command: GatewayCommand) {
        self.handle.send(command);
    }

    fn turn_on(&mut self, connection: &mut Connection) {
        self.side.on_turn(&mut connection.transport, false);
    }

    fn read_on(&mut self, connection: &mut Connection) {
        self.side.on_packets(&mut connection.transport);
    }
}

/// As `connect`, through the gateway handle and a binding's side.
pub(crate) fn connect_through_the_handle(handle: &GatewayHandle) -> (BoundGateway, Connection) {
    let number = handle.dial().expect("the gateway dials");
    let (side, wake) = handle.side_for(number);
    let mut gateway = BoundGateway {
        handle: handle.clone(),
        side,
        wake,
    };
    let mut connection = Connection::new(number);
    gateway.side.on_established(&mut connection.transport);
    gateway.turn_on(&mut connection);
    let control = connection.control_stream();
    connection.deliver(control, encoded(number, LinkMessage::HelloAccepted), false);
    gateway.read_on(&mut connection);
    gateway.turn_on(&mut connection);
    (gateway, connection)
}

/// What the daemon sent is read, then one turn runs.
pub(crate) fn step(gateway: &mut GatewayLink, connection: &mut Connection) {
    gateway.read(connection.number, &mut connection.transport, true);
    gateway.turn(connection.number, &mut connection.transport, false);
}

/// The shim takes everything queued.
pub(crate) fn drain(outputs: &mut GatewayOutputs) -> Vec<GatewayOutput> {
    let mut taken = Vec::new();
    while let Some(Some(output)) = outputs.recv().now_or_never() {
        taken.push(output);
    }
    taken
}

pub(crate) fn publications_of(
    outputs: &[GatewayOutput],
    id: u64,
) -> Vec<(ConnectionNumber, Vec<RouterFrame>)> {
    outputs
        .iter()
        .filter_map(|output| match output {
            GatewayOutput::PagePublished {
                request,
                connection,
                page,
            } if *request == RequestId(id) => Some((*connection, page.items.clone())),
            _ => None,
        })
        .collect()
}

/// Control pressure from the daemon while the shim does not read: a length
/// the gateway refuses, then one byte per read, so each read the gateway
/// makes is refused again. Returns the largest queue seen.
pub(crate) fn refused_control_reads(
    gateway: &mut impl DrivenGateway,
    connection: &mut Connection,
    outputs: &GatewayOutputs,
) -> usize {
    let control = connection.control_stream();
    connection.deliver(control, vec![0xFF; 4], false);
    let mut largest = outputs.queued_bytes();
    for _ in 0..100_000 {
        connection.deliver(control, vec![0], false);
        gateway.read_on(connection);
        largest = largest.max(outputs.queued_bytes());
    }
    largest
}

/// Each request's endings among `shown`, and the requests refused.
pub(crate) fn endings_and_refusals(
    shown: &[GatewayOutput],
) -> (BTreeMap<u64, Vec<PageEnd>>, BTreeSet<u64>) {
    let mut endings: BTreeMap<u64, Vec<PageEnd>> = BTreeMap::new();
    let mut refused = BTreeSet::new();
    for output in shown {
        match output {
            GatewayOutput::PageEnded { request, end } => {
                endings.entry(request.0).or_default().push(end.clone());
            }
            GatewayOutput::PageAskRefused { request, .. } => {
                refused.insert(request.0);
            }
            _ => {}
        }
    }
    (endings, refused)
}
