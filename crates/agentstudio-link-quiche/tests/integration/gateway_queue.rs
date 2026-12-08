//! The queue to the screen while the shim does not read: a checked page
//! waiting for room never outlives its connection (R33) or its deadline
//! (R18), and small outputs the daemon can repeat never take the queue past
//! its ceiling (R14).
//!
//! The real `GatewayLink`, driven turn by turn without a network: one
//! `MuxTransport` per connection stands in for QUIC, the test writes what
//! the daemon would send, and a hand-set clock replaces Tokio's.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agentstudio_link_core::LinkInstant;
use agentstudio_link_quiche::{
    GatewayCommand, GatewayLink, GatewayOutput, GatewayOutputs, LinkClock, NegativeControls,
};
use agentstudio_link_wire::limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_TRACKED_MEMORY_BYTES, PAGE_DEADLINE,
};
use agentstudio_link_wire::{
    CURRENT_WIRE_VERSION, ConnectionNumber, LinkFrame, LinkFrameDecoder, LinkMessage, PageEnd,
    PageFailureReason, RequestId, RouterFrame, encode_link_frame,
};
use futures_util::FutureExt;

use crate::mux_transport::{KIND_DATA, KIND_FIN, MuxFrame, MuxTransport};
use crate::turmoil_link::page;

/// A clock only the test moves.
struct HandSetClock {
    millis: AtomicU64,
}

impl HandSetClock {
    fn starting_at_zero() -> Arc<Self> {
        Arc::new(Self {
            millis: AtomicU64::new(0),
        })
    }

    fn set(&self, millis: u64) {
        self.millis.store(millis, Ordering::SeqCst);
    }
}

impl LinkClock for HandSetClock {
    fn now(&self) -> LinkInstant {
        LinkInstant::from_millis(self.millis.load(Ordering::SeqCst))
    }

    fn tokio_instant(&self, _at: LinkInstant) -> tokio::time::Instant {
        // The sans-I/O gateway never schedules a wake.
        tokio::time::Instant::now()
    }
}

/// One connection's transport and every message the gateway sent on it.
struct Connection {
    number: ConnectionNumber,
    transport: MuxTransport,
    decoders: BTreeMap<u64, LinkFrameDecoder>,
    sent: Vec<(u64, LinkMessage)>,
}

impl Connection {
    /// Takes what the gateway wrote since the last look.
    fn collect_sent(&mut self) {
        for frame in self.transport.take_outbound() {
            if frame.kind != KIND_DATA {
                continue;
            }
            let decoder = self.decoders.entry(frame.stream_id).or_default();
            for decoded in decoder.feed(&frame.bytes).unwrap() {
                self.sent.push((frame.stream_id, decoded.message));
            }
        }
    }

    fn control_stream(&mut self) -> u64 {
        self.collect_sent();
        self.sent
            .iter()
            .find(|(_, message)| matches!(message, LinkMessage::Hello))
            .map(|(stream, _)| *stream)
            .expect("the gateway said hello")
    }

    /// The stream each request was asked on.
    fn asked(&mut self) -> BTreeMap<RequestId, u64> {
        self.collect_sent();
        self.sent
            .iter()
            .filter_map(|(stream, message)| match message {
                LinkMessage::PageRequest(request) => Some((request.request_id, *stream)),
                _ => None,
            })
            .collect()
    }

    fn deliver(&mut self, stream_id: u64, bytes: Vec<u8>, fin: bool) {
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
    fn answer(&mut self, request: RequestId, items: &[RouterFrame]) {
        let stream = self.asked()[&request];
        let mut bytes = Vec::new();
        for item in items {
            bytes.extend(encoded(self.number, LinkMessage::PageItem(item.clone())));
        }
        bytes.extend(encoded(
            self.number,
            LinkMessage::PageEnd(PageEnd::Whole {
                as_of: 1,
                item_count: items.len() as u32,
            }),
        ));
        self.deliver(stream, bytes, true);
    }
}

fn encoded(connection: ConnectionNumber, message: LinkMessage) -> Vec<u8> {
    encode_link_frame(&LinkFrame {
        version: CURRENT_WIRE_VERSION,
        connection,
        message,
    })
    .unwrap()
}

fn item(fill: u8, len: usize) -> RouterFrame {
    RouterFrame::new(vec![fill; len]).unwrap()
}

/// Dials, finishes the handshake and has the daemon accept the hello.
fn connect(gateway: &mut GatewayLink) -> Connection {
    let number = gateway.dial().expect("the gateway dials");
    let mut connection = Connection {
        number,
        transport: MuxTransport::new(false),
        decoders: BTreeMap::new(),
        sent: Vec::new(),
    };
    gateway.established(number, &mut connection.transport);
    gateway.turn(number, &mut connection.transport, false);
    let control = connection.control_stream();
    connection.deliver(control, encoded(number, LinkMessage::HelloAccepted), false);
    step(gateway, &mut connection);
    connection
}

/// What the daemon sent is read, then one turn runs.
fn step(gateway: &mut GatewayLink, connection: &mut Connection) {
    gateway.read(connection.number, &mut connection.transport, true);
    gateway.turn(connection.number, &mut connection.transport, false);
}

/// The shim takes everything queued.
fn drain(outputs: &mut GatewayOutputs) -> Vec<GatewayOutput> {
    let mut taken = Vec::new();
    while let Some(Some(output)) = outputs.recv().now_or_never() {
        taken.push(output);
    }
    taken
}

fn publications_of(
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

/// Page 1 (500,000 B) is handed on and fills the queue the shim is not
/// reading; page 2 (300,000 B) is read whole and checked, and waits for room.
fn page_two_waiting_for_room(
    gateway: &mut GatewayLink,
    connection: &mut Connection,
) -> RouterFrame {
    gateway.push_command(GatewayCommand::RequestPage(page(1, "a")));
    gateway.push_command(GatewayCommand::RequestPage(page(2, "a")));
    gateway.turn(connection.number, &mut connection.transport, false);
    connection.answer(RequestId(1), &[item(1, 250_000), item(1, 250_000)]);
    let old_answer = item(2, 300_000);
    connection.answer(RequestId(2), std::slice::from_ref(&old_answer));
    step(gateway, connection);
    assert_eq!(gateway.stats().publications.get(&RequestId(1)), Some(&1));
    assert_eq!(
        gateway.stats().publications.get(&RequestId(2)),
        None,
        "page 2 is checked and waits for room in the queue"
    );
    old_answer
}

/// The first connection is lost while its checked page 2 waits for room.
/// On the second connection the shim reads again: page 2 is never handed on
/// from the first connection's answer under the second's number; it is
/// asked again and shown once, with the second connection's answer.
#[test]
fn gateway_queue_a_page_waiting_for_room_when_its_connection_is_lost_is_asked_again_never_shown_under_the_next()
 {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let old_answer = page_two_waiting_for_room(&mut gateway, &mut first);

    gateway.push_command(GatewayCommand::AbandonConnection);
    gateway.turn(first.number, &mut first.transport, false);
    let mut second = connect(&mut gateway);
    assert_ne!(first.number, second.number);

    // The shim reads again: the queue has room.
    let mut shown = drain(&mut outputs);
    gateway.turn(second.number, &mut second.transport, false);
    shown.extend(drain(&mut outputs));
    assert_eq!(
        publications_of(&shown, 2),
        vec![],
        "the first connection's answer is never handed on"
    );
    assert!(
        second.asked().contains_key(&RequestId(2)),
        "page 2 is asked again on the second connection"
    );

    let new_answer = item(3, 1_000);
    assert_ne!(new_answer, old_answer);
    second.answer(RequestId(2), std::slice::from_ref(&new_answer));
    step(&mut gateway, &mut second);
    shown.extend(drain(&mut outputs));
    assert_eq!(
        publications_of(&shown, 2),
        vec![(second.number, vec![new_answer])],
        "shown once, with the second connection's own answer"
    );
    assert_eq!(gateway.stats().publications.get(&RequestId(2)), Some(&1));
}

/// Page 2 is checked before its deadline and waits for room; the clock
/// reaches the deadline before the shim reads again. It ends with its
/// deadline passed and is never shown.
#[test]
fn gateway_queue_a_page_still_waiting_for_room_at_its_deadline_ends_unshown() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut first = connect(&mut gateway);
    page_two_waiting_for_room(&mut gateway, &mut first);

    clock.set(PAGE_DEADLINE.as_millis() as u64);
    let mut shown = drain(&mut outputs);
    gateway.turn(first.number, &mut first.transport, false);
    shown.extend(drain(&mut outputs));

    assert_eq!(publications_of(&shown, 2), vec![], "never shown");
    let endings: Vec<&PageEnd> = shown
        .iter()
        .filter_map(|output| match output {
            GatewayOutput::PageEnded { request, end } if *request == RequestId(2) => Some(end),
            _ => None,
        })
        .collect();
    assert_eq!(
        endings,
        vec![&PageEnd::Failed {
            reason: PageFailureReason::DeadlinePassed
        }]
    );
    assert_eq!(gateway.stats().publications.get(&RequestId(2)), None);
}

/// While the shim does not read, the daemon repeats its hello acceptance
/// 200,000 times on the control stream and then sends a control frame the
/// gateway refuses, followed by one byte at a time. The queue never passes
/// its ceiling, and a page ending the link owes the screen still gets in.
#[test]
fn gateway_queue_repeated_control_outputs_never_take_the_queue_past_its_ceiling() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let control = first.control_stream();
    // A page the daemon is still reading when the screen cancels it.
    gateway.push_command(GatewayCommand::RequestPage(page(9, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert!(first.asked().contains_key(&RequestId(9)));

    let hello = encoded(first.number, LinkMessage::HelloAccepted);
    let repeated: Vec<u8> = hello
        .iter()
        .copied()
        .cycle()
        .take(hello.len() * 200_000)
        .collect();
    first.deliver(control, repeated, false);
    step(&mut gateway, &mut first);
    let mut largest = outputs.queued_bytes();
    assert!(
        largest <= GATEWAY_OUTPUT_QUEUE_BYTES,
        "200,000 repeated hello acceptances: {largest} B queued, ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B"
    );

    // A length the gateway refuses, then one byte per read: each read the
    // gateway makes is refused again.
    first.deliver(control, vec![0xFF; 4], false);
    for _ in 0..100_000 {
        first.deliver(control, vec![0], false);
        gateway.read(first.number, &mut first.transport, true);
        largest = largest.max(outputs.queued_bytes());
    }
    gateway.turn(first.number, &mut first.transport, false);
    largest = largest.max(outputs.queued_bytes());
    println!(
        "largest queue {largest} B (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), tracked peak {} B",
        gateway.stats().peak_tracked_bytes
    );
    assert!(
        largest <= GATEWAY_OUTPUT_QUEUE_BYTES,
        "repeated refusals: {largest} B queued, ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B"
    );
    assert!(gateway.stats().peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // The screen cancels page 9: its ending still reaches the queue.
    gateway.push_command(GatewayCommand::CancelPage(RequestId(9)));
    gateway.turn(first.number, &mut first.transport, false);
    assert!(outputs.queued_bytes() <= GATEWAY_OUTPUT_QUEUE_BYTES);
    let shown = drain(&mut outputs);
    assert!(
        shown.iter().any(|output| matches!(
            output,
            GatewayOutput::PageEnded { request, end: PageEnd::Cancelled } if *request == RequestId(9)
        )),
        "the cancelled page's ending is queued"
    );
}
