//! The queue to the screen while the shim does not read: a checked page
//! waiting for room never outlives its connection (R33) or its deadline
//! (R18), and small outputs the daemon can repeat never take the queue past
//! its ceiling (R14).
//!
//! The real `GatewayLink`, driven turn by turn without a network: one
//! `MuxTransport` per connection stands in for QUIC, the test writes what
//! the daemon would send, and a hand-set clock replaces Tokio's. Where the
//! shim's own reading matters, the link is driven through the real
//! `GatewayHandle` and its per-connection `GatewaySide`, as a transport
//! binding drives it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use agentstudio_link_core::page::REMEMBERED_ENDED_REQUESTS;
use agentstudio_link_core::{LinkInstant, PageAskRefusal};
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, GatewayLink, GatewayOutput, GatewayOutputs, GatewaySide,
    LinkClock, LinkSide, NegativeControls,
};
use agentstudio_link_wire::limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_PAGE_ASKS_IN_FLIGHT, GATEWAY_TRACKED_MEMORY_BYTES,
    PAGE_DEADLINE,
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

    /// How many page requests the gateway has sent on this connection.
    fn pages_asked(&mut self) -> usize {
        self.collect_sent();
        self.sent
            .iter()
            .filter(|(_, message)| matches!(message, LinkMessage::PageRequest(_)))
            .count()
    }

    /// Answers `request` as `answer` does, but only on a stream asked for it
    /// after everything already answered: a replay the gateway refused has
    /// no new stream to answer on.
    fn answer_if_asked(&mut self, request: RequestId, items: &[RouterFrame]) {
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

/// The two ways the tests drive a gateway: the bare `GatewayLink`, or the
/// `GatewayHandle` through one connection's `GatewaySide`, as a transport
/// binding does.
trait DrivenGateway {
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

/// A gateway handle and the side a binding holds for its one connection.
struct BoundGateway {
    handle: GatewayHandle,
    side: GatewaySide,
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
fn connect_through_the_handle(handle: &GatewayHandle) -> (BoundGateway, Connection) {
    let number = handle.dial().expect("the gateway dials");
    let (side, _wake) = handle.side_for(number);
    let mut gateway = BoundGateway {
        handle: handle.clone(),
        side,
    };
    let mut connection = Connection {
        number,
        transport: MuxTransport::new(false),
        decoders: BTreeMap::new(),
        sent: Vec::new(),
    };
    gateway.side.on_established(&mut connection.transport);
    gateway.turn_on(&mut connection);
    let control = connection.control_stream();
    connection.deliver(control, encoded(number, LinkMessage::HelloAccepted), false);
    gateway.read_on(&mut connection);
    gateway.turn_on(&mut connection);
    (gateway, connection)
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

/// Control pressure from the daemon while the shim does not read: a length
/// the gateway refuses, then one byte per read, so each read the gateway
/// makes is refused again. Returns the largest queue seen.
fn refused_control_reads(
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

    largest = largest.max(refused_control_reads(&mut gateway, &mut first, &outputs));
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

/// Control pressure, then asks one per turn until the gateway stops taking
/// asks and its refusals fill the queue so it cannot take one more output;
/// then the clock reaches the deadline of every ask taken, whose endings are
/// held. Returns the asks and the largest queue seen.
fn every_ask_taken_expires_into_a_full_queue(
    clock: &HandSetClock,
    gateway: &mut impl DrivenGateway,
    first: &mut Connection,
    outputs: &GatewayOutputs,
) -> (Vec<u64>, usize) {
    let each = std::mem::size_of::<GatewayOutput>();
    let mut largest = refused_control_reads(gateway, first, outputs);
    let mut asked = Vec::new();
    while GATEWAY_OUTPUT_QUEUE_BYTES - outputs.queued_bytes() >= each && asked.len() < 5_000 {
        let id = asked.len() as u64 + 1;
        gateway.command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn_on(first);
        asked.push(id);
        largest = largest.max(outputs.queued_bytes());
    }
    assert!(
        GATEWAY_OUTPUT_QUEUE_BYTES - outputs.queued_bytes() < each,
        "the queue cannot take one more output: {} B queued",
        outputs.queued_bytes()
    );
    clock.set(PAGE_DEADLINE.as_millis() as u64);
    gateway.turn_on(first);
    largest = largest.max(outputs.queued_bytes());
    (asked, largest)
}

/// Each request's endings among `shown`, and the requests refused.
fn endings_and_refusals(shown: &[GatewayOutput]) -> (BTreeMap<u64, Vec<PageEnd>>, BTreeSet<u64>) {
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

/// Under control pressure, with the shim not reading, the screen asks until
/// the gateway stops taking asks, and its refusals fill the queue until it
/// cannot take one more output. Every ask taken then reaches its deadline at
/// once: their endings need far more room than is left. The queue stays
/// within its ceiling and the gateway within 3 MiB; once the shim reads
/// again, every ask taken gets exactly one `DeadlinePassed` ending and every
/// ask not taken gets its refusal and no ending.
#[test]
fn gateway_queue_every_ask_taken_gets_exactly_one_ending_when_all_expire_into_a_full_queue() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut first = connect(&mut gateway);
    let (asked, largest) =
        every_ask_taken_expires_into_a_full_queue(&clock, &mut gateway, &mut first, &outputs);
    let held = gateway.stats().owed_outputs_waiting;
    println!(
        "{} asks, largest queue {largest} B (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), \
         {held} endings held at the deadline, tracked peak {} B",
        asked.len(),
        gateway.stats().peak_tracked_bytes
    );
    assert!(largest <= GATEWAY_OUTPUT_QUEUE_BYTES);
    assert!(gateway.stats().peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    assert_eq!(
        held, GATEWAY_PAGE_ASKS_IN_FLIGHT,
        "every ending is held while the queue has no room"
    );

    // The shim reads again.
    let mut shown = drain(&mut outputs);
    gateway.turn(first.number, &mut first.transport, false);
    shown.extend(drain(&mut outputs));

    let (endings, refused) = endings_and_refusals(&shown);
    let taken: Vec<u64> = asked
        .iter()
        .copied()
        .filter(|id| !refused.contains(id))
        .collect();
    assert_eq!(taken.len(), GATEWAY_PAGE_ASKS_IN_FLIGHT);
    assert_eq!(
        taken.len() + refused.len(),
        asked.len(),
        "every ask not taken was told so"
    );
    let deadline_passed = PageEnd::Failed {
        reason: PageFailureReason::DeadlinePassed,
    };
    for id in &taken {
        assert_eq!(
            endings.get(id),
            Some(&vec![deadline_passed.clone()]),
            "ask {id} gets exactly one ending"
        );
    }
    assert!(
        refused.iter().all(|id| !endings.contains_key(id)),
        "an ask not taken is owed no ending"
    );
    assert_eq!(gateway.stats().owed_outputs_waiting, 0);
    assert_eq!(gateway.stats().outputs_dropped_at_ceiling, 0);
}

/// As above, and then the connection is lost while every ending is held, so
/// its loss is held behind them. No new connection is dialled. The shim
/// reads again and a turn runs for the lost connection: every held ending,
/// then the loss, reaches the screen before any redial.
#[test]
fn gateway_queue_held_endings_and_the_loss_reach_the_screen_with_no_connection() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock.clone(), NegativeControls::none());
    let mut first = connect(&mut gateway);
    let (asked, _) =
        every_ask_taken_expires_into_a_full_queue(&clock, &mut gateway, &mut first, &outputs);
    gateway.push_command(GatewayCommand::AbandonConnection);
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(gateway.current_connection(), None, "no connection now");
    assert_eq!(
        gateway.stats().owed_outputs_waiting,
        GATEWAY_PAGE_ASKS_IN_FLIGHT + 1,
        "every ending and the loss are held"
    );

    // The shim reads; the old connection's binding runs one last turn.
    let mut shown = drain(&mut outputs);
    gateway.turn(first.number, &mut first.transport, false);
    shown.extend(drain(&mut outputs));
    assert_eq!(gateway.current_connection(), None, "nothing was redialled");
    assert_eq!(gateway.stats().owed_outputs_waiting, 0);

    let (endings, refused) = endings_and_refusals(&shown);
    let deadline_passed = PageEnd::Failed {
        reason: PageFailureReason::DeadlinePassed,
    };
    let taken: Vec<u64> = asked
        .iter()
        .copied()
        .filter(|id| !refused.contains(id))
        .collect();
    assert_eq!(taken.len(), GATEWAY_PAGE_ASKS_IN_FLIGHT);
    for id in &taken {
        assert_eq!(
            endings.get(id),
            Some(&vec![deadline_passed.clone()]),
            "ask {id} gets exactly one ending with no connection"
        );
    }
    let last_ending = shown
        .iter()
        .rposition(|output| matches!(output, GatewayOutput::PageEnded { .. }));
    let loss = shown.iter().position(|output| {
        matches!(output, GatewayOutput::ConnectionLost { connection } if *connection == first.number)
    });
    assert!(
        loss.is_some(),
        "the loss reaches the screen with no connection"
    );
    assert!(
        loss > last_ending,
        "the loss comes after the endings held before it"
    );
}

/// Through the gateway handle and a binding's side: every ask taken expires
/// into a full queue, then the connection closes (the binding's close
/// callback) holding 64 endings and the loss. After that nothing drives the
/// link: no turn, no read, no explicit delivery call. The shim only takes
/// outputs, and that alone delivers every ending, then the loss.
#[test]
fn gateway_queue_the_shims_reading_alone_delivers_held_endings_and_the_loss_after_close() {
    let clock = HandSetClock::starting_at_zero();
    let (handle, mut outputs) = GatewayHandle::new(clock.clone(), NegativeControls::none());
    let (mut gateway, mut first) = connect_through_the_handle(&handle);
    let (asked, _) =
        every_ask_taken_expires_into_a_full_queue(&clock, &mut gateway, &mut first, &outputs);
    assert_eq!(
        handle.stats().owed_outputs_waiting,
        GATEWAY_PAGE_ASKS_IN_FLIGHT
    );

    // The transport closes: the binding reports it, and then stops.
    gateway.side.on_closed();
    let lost = first.number;
    drop(gateway);
    drop(first);
    assert_eq!(handle.current_connection(), None);

    // The shim reads, and does nothing else.
    let shown = drain(&mut outputs);
    assert_eq!(handle.current_connection(), None, "nothing was redialled");
    assert_eq!(handle.stats().owed_outputs_waiting, 0, "nothing is held");

    let (endings, refused) = endings_and_refusals(&shown);
    let taken: Vec<u64> = asked
        .iter()
        .copied()
        .filter(|id| !refused.contains(id))
        .collect();
    assert_eq!(taken.len(), GATEWAY_PAGE_ASKS_IN_FLIGHT);
    let deadline_passed = PageEnd::Failed {
        reason: PageFailureReason::DeadlinePassed,
    };
    for id in &taken {
        assert_eq!(
            endings.get(id),
            Some(&vec![deadline_passed.clone()]),
            "ask {id} gets exactly one ending from the shim's reading alone"
        );
    }
    let last_ending = shown
        .iter()
        .rposition(|output| matches!(output, GatewayOutput::PageEnded { .. }));
    let loss = shown.iter().position(
        |output| matches!(output, GatewayOutput::ConnectionLost { connection } if *connection == lost),
    );
    assert!(loss.is_some(), "the loss reaches the shim");
    assert!(
        loss > last_ending,
        "the loss comes after the endings held before it"
    );
}

/// Answers, with `items`, every page the gateway has asked for and the test
/// has not answered yet, then reads and turns.
fn answer_new_asks(
    gateway: &mut GatewayLink,
    connection: &mut Connection,
    answered: &mut BTreeSet<u64>,
    items: &[RouterFrame],
) {
    let new_asks: Vec<u64> = connection
        .asked()
        .keys()
        .map(|request| request.0)
        .filter(|id| !answered.contains(id))
        .collect();
    for id in new_asks {
        connection.answer(RequestId(id), items);
        answered.insert(id);
    }
    step(gateway, connection);
}

/// 300 pages of 64 empty items each are asked one after another while the
/// shim does not read. A queued page is charged each item's slot, so the
/// queue stops taking pages long before all 300 are shown: pages wait,
/// the queue stays within its ceiling and the gateway within 3 MiB. Once
/// the shim reads again, every page is shown once.
#[test]
fn gateway_queue_pages_of_empty_items_are_charged_their_slots_and_wait_for_the_shim() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let empty_items = vec![item(0, 0); 64];
    let pages = 300u64;
    let mut answered = BTreeSet::new();
    let mut largest = 0;
    for id in 1..=pages {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        answer_new_asks(&mut gateway, &mut first, &mut answered, &empty_items);
        largest = largest.max(outputs.queued_bytes());
    }
    let held = gateway.stats().clone();
    let shown_while_undrained = held.publications.len();
    let slot_storage = shown_while_undrained * 64 * std::mem::size_of::<RouterFrame>();
    println!(
        "{shown_while_undrained} of {pages} pages queued while the shim did not read: \
         {} B queued ({slot_storage} B of item slots), largest {largest} B \
         (ceiling {GATEWAY_OUTPUT_QUEUE_BYTES} B), tracked peak {} B",
        outputs.queued_bytes(),
        held.peak_tracked_bytes
    );
    assert!(
        (shown_while_undrained as u64) < pages,
        "the queue holds pages back once their slots fill it"
    );
    assert!(
        outputs.queued_bytes() >= slot_storage,
        "the queue counts the item slots it holds"
    );
    assert!(largest <= GATEWAY_OUTPUT_QUEUE_BYTES);
    assert!(held.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // The shim reads again: every ask the gateway took is shown, once; an
    // ask past the in-flight limit (pages waiting for the shim count) was
    // refused and is never shown.
    let mut shown = Vec::new();
    for _ in 0..1_000 {
        shown.extend(drain(&mut outputs));
        if gateway.stats().publications.len() == answered.len()
            && first.asked().len() == answered.len()
        {
            break;
        }
        gateway.turn(first.number, &mut first.transport, false);
        answer_new_asks(&mut gateway, &mut first, &mut answered, &empty_items);
    }
    shown.extend(drain(&mut outputs));
    let (_, refused) = endings_and_refusals(&shown);
    println!("{} asks refused at the in-flight limit", refused.len());
    for id in 1..=pages {
        let publications = publications_of(&shown, id);
        if refused.contains(&id) {
            assert!(publications.is_empty(), "refused ask {id} is never shown");
        } else {
            assert_eq!(publications.len(), 1, "page {id} is shown once");
            assert_eq!(publications[0].1.len(), 64);
        }
    }
    assert_eq!(
        answered.len() + refused.len(),
        pages as usize,
        "every ask was taken and shown, or refused"
    );
}

/// F12 at the cap: 1,282 requests with scattered even numbers 10 to 2,572
/// are asked, answered and shown in order, so 258 are forgotten and the
/// lowest two fold into the floor 12. A never-asked 11 asks nothing of the
/// daemon and the screen is told why (R17); an exact replay of 14 asks
/// nothing and shows nothing (V5); a never-asked 13 is asked and shown once;
/// the gateway stays within 3 MiB (R14).
#[test]
fn gateway_queue_at_the_folded_floor_a_lower_number_is_refused_with_its_reason() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let answer = [item(7, 100)];
    for index in 0..1_282u64 {
        let id = 10 + 2 * index;
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        first.answer(RequestId(id), &answer);
        step(&mut gateway, &mut first);
        assert_eq!(publications_of(&drain(&mut outputs), id).len(), 1);
    }

    // A never-asked number at or below the floor: refused, with its reason.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(11, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(first.pages_asked(), asked_before, "no daemon ask for 11");
    assert_eq!(gateway.stats().page_request_bodies, 0, "no body installed");
    assert_eq!(
        drain(&mut outputs),
        vec![GatewayOutput::PageAskRefused {
            request: RequestId(11),
            reason: PageAskRefusal::BelowReplayFloor,
        }],
        "the screen is told why 11 was not taken"
    );

    // An exact replay kept in a range: refused silently.
    gateway.push_command(GatewayCommand::RequestPage(page(14, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    first.answer_if_asked(RequestId(14), &answer);
    step(&mut gateway, &mut first);
    assert_eq!(first.pages_asked(), asked_before, "no daemon ask for 14");
    assert!(
        drain(&mut outputs).is_empty(),
        "a replay is dropped without a word"
    );

    // A never-asked number above the floor: taken and shown once.
    gateway.push_command(GatewayCommand::RequestPage(page(13, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(first.pages_asked(), asked_before + 1, "13 is asked");
    first.answer(RequestId(13), &answer);
    step(&mut gateway, &mut first);
    assert_eq!(
        publications_of(&drain(&mut outputs), 13),
        vec![(first.number, answer.to_vec())]
    );
    let stats = gateway.stats();
    assert!(stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    println!(
        "after 1,282 scattered requests: tracked {} B, peak {} B",
        stats.tracked_bytes, stats.peak_tracked_bytes
    );
}

/// F12: requests 2 to 1,026 are asked, answered and shown in order, so
/// request 2 is forgotten in full. Request 1, never asked before, is still
/// asked of the daemon and shown once; a replay of request 2 asks nothing
/// of the daemon and shows nothing again; the gateway stays within 3 MiB.
#[test]
fn gateway_queue_a_lower_number_never_asked_is_taken_while_a_forgotten_one_is_refused() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let answer = [item(7, 100)];
    for id in 2..=1_026u64 {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        first.answer(RequestId(id), &answer);
        step(&mut gateway, &mut first);
        assert_eq!(publications_of(&drain(&mut outputs), id).len(), 1);
    }

    // Request 1, never asked: taken, asked of the daemon, shown once.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(1, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(
        first.pages_asked(),
        asked_before + 1,
        "request 1 is asked of the daemon"
    );
    first.answer(RequestId(1), &answer);
    step(&mut gateway, &mut first);
    let shown = drain(&mut outputs);
    assert_eq!(
        publications_of(&shown, 1),
        vec![(first.number, answer.to_vec())],
        "request 1 is shown once"
    );

    // Request 2, forgotten in full, replayed: refused.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(2, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    first.answer_if_asked(RequestId(2), &answer);
    step(&mut gateway, &mut first);
    assert_eq!(
        first.pages_asked(),
        asked_before,
        "no daemon ask for a replay of a forgotten request"
    );
    let after_replay = drain(&mut outputs);
    assert!(
        after_replay.is_empty(),
        "nothing new for the screen: {after_replay:?}"
    );
    let stats = gateway.stats();
    assert_eq!(stats.page_request_bodies, 0);
    assert!(stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);
    println!(
        "after 1,026 requests: {} remembered, tracked {} B, peak {} B",
        stats.remembered_page_requests, stats.tracked_bytes, stats.peak_tracked_bytes
    );
}

/// 2,100 page requests asked, answered and shown one after another on one
/// connection: the gateway keeps no request body once a request ends, its
/// page machine and publication counters remember at most a fixed number of
/// requests, and its tracked memory stops growing. A recent request number
/// asked again is refused and nothing is asked of the daemon.
#[test]
fn gateway_queue_two_thousand_requests_in_a_row_keep_what_the_gateway_remembers_bounded() {
    let clock = HandSetClock::starting_at_zero();
    let (mut gateway, mut outputs) = GatewayLink::new(clock, NegativeControls::none());
    let mut first = connect(&mut gateway);
    let mut tracked_at_the_limit = None;
    for id in 1..=2_100u64 {
        gateway.push_command(GatewayCommand::RequestPage(page(id, "a")));
        gateway.turn(first.number, &mut first.transport, false);
        first.answer(RequestId(id), &[item(7, 100)]);
        step(&mut gateway, &mut first);
        let shown = drain(&mut outputs);
        assert_eq!(
            publications_of(&shown, id).len(),
            1,
            "request {id} is shown once"
        );
        let stats = gateway.stats();
        assert_eq!(
            stats.page_request_bodies, 0,
            "no body kept after request {id}"
        );
        assert!(stats.remembered_page_requests <= REMEMBERED_ENDED_REQUESTS);
        assert!(stats.publications.len() <= REMEMBERED_ENDED_REQUESTS);
        if id == 1_100 {
            gateway.turn(first.number, &mut first.transport, false);
            tracked_at_the_limit = Some(gateway.stats().tracked_bytes);
        }
    }
    gateway.turn(first.number, &mut first.transport, false);
    let stats = gateway.stats();
    println!(
        "after 2,100 requests: {} remembered, {} bodies, {} publication counters, tracked {} B \
         (at 1,100: {tracked_at_the_limit:?} B), peak {} B",
        stats.remembered_page_requests,
        stats.page_request_bodies,
        stats.publications.len(),
        stats.tracked_bytes,
        stats.peak_tracked_bytes
    );
    assert_eq!(stats.remembered_page_requests, REMEMBERED_ENDED_REQUESTS);
    assert_eq!(
        Some(stats.tracked_bytes),
        tracked_at_the_limit,
        "tracked memory stopped growing"
    );
    assert!(stats.peak_tracked_bytes <= GATEWAY_TRACKED_MEMORY_BYTES);

    // A recent number again: refused, nothing asked of the daemon.
    let asked_before = first.pages_asked();
    gateway.push_command(GatewayCommand::RequestPage(page(2_100, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    assert_eq!(first.pages_asked(), asked_before);
    assert_eq!(
        gateway.stats().publications.get(&RequestId(2_100)),
        Some(&1)
    );
    assert!(drain(&mut outputs).is_empty(), "nothing new for the screen");

    // The first request, long forgotten in full, replayed: still refused.
    // Nothing is asked of the daemon, even if it were answered, and
    // nothing is shown a second time.
    gateway.push_command(GatewayCommand::RequestPage(page(1, "a")));
    gateway.turn(first.number, &mut first.transport, false);
    first.answer_if_asked(RequestId(1), &[item(7, 100)]);
    step(&mut gateway, &mut first);
    assert_eq!(
        first.pages_asked(),
        asked_before,
        "no daemon ask for a replayed, forgotten request number"
    );
    assert_eq!(gateway.stats().page_request_bodies, 0, "no body installed");
    let after_replay = drain(&mut outputs);
    assert_eq!(
        publications_of(&after_replay, 1),
        vec![],
        "request 1 is never shown a second time"
    );
    assert!(after_replay.is_empty(), "nothing new for the screen");
}
