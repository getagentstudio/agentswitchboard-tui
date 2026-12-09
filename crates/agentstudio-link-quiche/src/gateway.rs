//! The gateway side of the link (M9 with M5, M6, M7): it opens every stream,
//! one per page-kind request and one per follow (D13), drives the
//! connection, page and follow machines, and lets only the current
//! connection's data through (R33).
//!
//! Sans-I/O: the transport binding calls `read` and `turn` with the
//! connection they serve; commands arrive in a queue; outputs leave on a
//! channel. The machines outlive any one connection, so a page asked before
//! a loss is read again on the next connection within its own deadline.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use agentstudio_link_core::{
    AskClass, ConnectionEvent, ConnectionMachine, ConnectionState, FollowEffect, FollowMachine,
    LinkInstant, PageAskRefusal, PageEffect, PageKind, PageTable, StreamRef, WitnessAnswer,
};
use agentstudio_link_wire::{
    ApplicationTag, CURRENT_WIRE_VERSION, CheckedPage, ConnectionNumber, ControlRefusal,
    EventNumber, FollowEnd, FollowRequest, FollowStart, FramingError, LinkFrame, LinkFrameDecoder,
    LinkMessage, OfferClass, PageEnd, PageQuery, PageRequest, PageStreamReader, RequestId,
    RouterFrame, ScreenFocus, SessionRef, StreamHeader, StreamKind, WireVersion, encode_link_frame,
};

use agentstudio_link_core::ended_ids::FORGOTTEN_ID_RANGES_MAX_BYTES;
use agentstudio_link_core::page::{
    ABANDONED_STREAM_RECORD_BYTES, ENDED_REQUEST_RECORD_BYTES, OPEN_REQUEST_RECORD_BYTES,
    REMEMBERED_ENDED_REQUESTS,
};
use agentstudio_link_wire::limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_OUTPUT_RESERVE_BYTES, GATEWAY_PAGE_ASKS_IN_FLIGHT,
    GATEWAY_TRACKED_MEMORY_BYTES, MAX_LINK_BODY_BYTES, PAGE_ABANDONING_SLOTS, PAGE_READING_SLOTS,
    PAGE_ROOM_BYTES,
};
use agentstudio_link_wire::messages::{MAX_SEARCH_TEXT_BYTES, MAX_SESSION_ID_BYTES};

use crate::clock::LinkClock;
use crate::controls::NegativeControls;
use crate::outputs::{GatewayOutputs, OutputQueue, QueueAtCeiling, output_queue};
use crate::transport::{BIDI_STREAM_STEP, LinkTransport, TransportError, first_local_bidi_stream};

/// What the shim (or a test harness standing in for it) asks of the link.
#[derive(Clone, Debug)]
pub enum GatewayCommand {
    RequestPage(PageRequest),
    CancelPage(RequestId),
    /// Open the live follow for a session after a witnessed baseline.
    OpenFollow {
        session: SessionRef,
        after: EventNumber,
        focus: ScreenFocus,
    },
    Switch(ScreenFocus),
    /// The screen's consumer stops reading this page (a stalled reader).
    PausePageReading(RequestId),
    /// Room returns locally for this page.
    ResumePageReading(RequestId),
    PauseFollowReading,
    ResumeFollowReading,
    Witness(WitnessAnswer),
    ReportLost,
    BaselineWitnessed {
        history: u64,
        cut: EventNumber,
    },
    /// The gateway has decided the current connection is lost (silence or
    /// blackout); nothing more from it is shown.
    AbandonConnection,
}

/// What the link hands back to the shim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayOutput {
    HelloAccepted {
        connection: ConnectionNumber,
    },
    ControlRefused(ControlRefusal),
    /// A whole, checked page; at most once per request (with the fence).
    PagePublished {
        request: RequestId,
        connection: ConnectionNumber,
        page: CheckedPage,
    },
    PageEnded {
        request: RequestId,
        end: PageEnd,
    },
    /// The gateway did not take this ask, for the reason named (R17):
    /// `GATEWAY_PAGE_ASKS_IN_FLIGHT` asks are already in flight, or the
    /// number is at or below the replay floor. Nothing was asked of the
    /// daemon and no ending will follow.
    PageAskRefused {
        request: RequestId,
        reason: PageAskRefusal,
    },
    LiveEvent {
        event: EventNumber,
        frame: RouterFrame,
    },
    /// The follow's named ending as it arrived on the current connection,
    /// before the follow machine acts on it.
    FollowEnded(FollowEnd),
    Follow(FollowEffect),
    ConnectionLost {
        connection: ConnectionNumber,
    },
    FrameRefused(FramingError),
}

/// Counters a check can read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatewayStats {
    /// The link's own memory now: frames being read, pages being assembled,
    /// bytes waiting to be written and the queue to the screen.
    pub tracked_bytes: usize,
    pub peak_tracked_bytes: usize,
    pub stale_frames_dropped: u64,
    /// Outputs the queue to the screen refused because they would have
    /// taken it past its ceiling (R14), whether held or dropped.
    pub outputs_refused_at_ceiling: u64,
    /// Owed outputs (page endings, floor refusals, a lost connection) the
    /// queue refused,
    /// held now until it has room. Never more than `OWED_OUTPUTS_MAX`.
    pub owed_outputs_waiting: usize,
    /// Outputs refused at the ceiling and not held: anything not owed.
    pub outputs_dropped_at_ceiling: u64,
    /// Publications per request, for the most recent
    /// `REMEMBERED_ENDED_REQUESTS` requests published.
    pub publications: BTreeMap<RequestId, u32>,
    /// Request bodies kept to ask again after a loss: open requests only.
    pub page_request_bodies: usize,
    /// Requests the page machine holds: open ones and remembered endings.
    pub remembered_page_requests: usize,
    pub local_wake_reads: u64,
    pub packet_reads: u64,
    /// The first read that took page bytes with no packet behind it (A11).
    pub first_local_wake_page_read: Option<LocalWakePageRead>,
}

/// A read of page bytes that the link's own wake made, not a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalWakePageRead {
    pub at: LinkInstant,
    /// How many packet-driven reads had happened before it.
    pub packet_reads_before: u64,
}

#[derive(Debug)]
enum GatewayStream {
    Control(LinkFrameDecoder),
    Page {
        request: RequestId,
        reader: PageStreamReader,
    },
    Follow {
        decoder: LinkFrameDecoder,
        /// The follow's named ending arrived; a finish after it is clean.
        ended: bool,
    },
    Abandoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelloState {
    Sent,
    Accepted,
    Refused,
}

#[derive(Debug)]
struct ConnectionStreams {
    hello: HelloState,
    next_stream: u64,
    streams: BTreeMap<u64, GatewayStream>,
    outbound: BTreeMap<u64, (VecDeque<u8>, bool)>,
    shutdowns: Vec<u64>,
}

#[derive(Debug)]
struct GatewayFollow {
    session: SessionRef,
    focus: ScreenFocus,
    machine: FollowMachine,
    stream: Option<(ConnectionNumber, u64)>,
    paused: bool,
    pending_open: Option<EventNumber>,
}

/// What one stream's bytes decoded to, taken out of the borrow first.
enum Decoded {
    Control(Result<Vec<LinkFrame>, FramingError>),
    Follow(Result<Vec<LinkFrame>, FramingError>),
    /// The page reader's verdict and the frames it dropped for naming
    /// another connection.
    Page(Result<(), FramingError>, u64),
    Nothing,
}

const READ_CHUNK: usize = 16 * 1024;
/// What a control-stream read may queue beyond the one output
/// `has_room_for` already counts: one read queues at most two outputs (the
/// hello's answer and a refusal, or one refused frame).
const CONTROL_READ_OUTPUT_BYTES: usize = std::mem::size_of::<GatewayOutput>();

/// The most `BelowReplayFloor` refusals held at once. An ask that would add
/// one more waits, with every command behind it, in the command queue until
/// the screen takes what is held (R14, R17).
pub const HELD_FLOOR_REFUSALS_MAX: usize = GATEWAY_PAGE_ASKS_IN_FLIGHT;

/// The most owed outputs held at once: one ending per ask in flight (an ask
/// counts as in flight until its ending is in the queue), the floor
/// refusals held, and one lost connection, since a newer loss replaces an
/// older one still held.
pub const OWED_OUTPUTS_MAX: usize = GATEWAY_PAGE_ASKS_IN_FLIGHT + HELD_FLOOR_REFUSALS_MAX + 1;

// Every owed output held at once fits the queue's reserve once the screen
// reads again, and in A6's 3 MiB beside the page rooms, one live frame and a
// full queue.
const _: () = assert!(
    OWED_OUTPUTS_MAX * std::mem::size_of::<GatewayOutput>() <= GATEWAY_OUTPUT_RESERVE_BYTES
);
/// Tracked memory per kept request body at its largest: its map entry,
/// twice over for the map's nodes, plus its session names and search text.
const REQUEST_BODY_RECORD_MAX_BYTES: usize = 2
    * (std::mem::size_of::<RequestId>() + std::mem::size_of::<PageRequest>())
    + 2 * MAX_SESSION_ID_BYTES
    + MAX_SEARCH_TEXT_BYTES;
/// Tracked memory per publication counter kept in the stats: its map entry,
/// twice over, and its place in the order the counters are forgotten in.
const PUBLICATION_RECORD_BYTES: usize = 2
    * (std::mem::size_of::<RequestId>() + std::mem::size_of::<u32>())
    + std::mem::size_of::<RequestId>();

// A6's 3 MiB holds everything the gateway keeps at its largest: three page
// rooms, one live frame being read, a full queue to the screen, every owed
// output held (endings, floor refusals and a loss), the open asks with their
// bodies, the remembered endings with
// their publication counters, the forgotten request numbers at their cap,
// and the stopped streams still counted.
const _: () = assert!(
    PAGE_READING_SLOTS * PAGE_ROOM_BYTES
        + MAX_LINK_BODY_BYTES
        + GATEWAY_OUTPUT_QUEUE_BYTES
        + OWED_OUTPUTS_MAX * std::mem::size_of::<GatewayOutput>()
        + GATEWAY_PAGE_ASKS_IN_FLIGHT * (OPEN_REQUEST_RECORD_BYTES + REQUEST_BODY_RECORD_MAX_BYTES)
        + REMEMBERED_ENDED_REQUESTS * (ENDED_REQUEST_RECORD_BYTES + PUBLICATION_RECORD_BYTES)
        + FORGOTTEN_ID_RANGES_MAX_BYTES
        + PAGE_ABANDONING_SLOTS * ABANDONED_STREAM_RECORD_BYTES
        <= GATEWAY_TRACKED_MEMORY_BYTES
);

/// A kept request body's tracked memory: its entry and its strings.
fn request_body_bytes(request: &PageRequest) -> usize {
    let search = match &request.query {
        PageQuery::Search { text } => text.len(),
        PageQuery::History { .. } | PageQuery::Inspect { .. } => 0,
    };
    2 * (std::mem::size_of::<RequestId>() + std::mem::size_of::<PageRequest>())
        + request.session.session_id.len()
        + request.focus.session.session_id.len()
        + search
}

/// Outputs the link owes the screen and never drops: a request's ending
/// (R17, R18), an ask refused at the replay floor (R17) and a lost
/// connection. An `AsksInFlight` refusal is not owed: it is dropped and
/// counted at the ceiling.
fn is_owed(output: &GatewayOutput) -> bool {
    matches!(
        output,
        GatewayOutput::PageEnded { .. }
            | GatewayOutput::PageAskRefused {
                reason: PageAskRefusal::BelowReplayFloor,
                ..
            }
            | GatewayOutput::ConnectionLost { .. }
    )
}

pub struct GatewayLink {
    clock: Arc<dyn LinkClock>,
    controls: NegativeControls,
    version: WireVersion,
    connection: ConnectionMachine,
    pages: PageTable,
    requests: BTreeMap<RequestId, PageRequest>,
    paused_pages: BTreeSet<RequestId>,
    follow: Option<GatewayFollow>,
    focus: Option<ScreenFocus>,
    commands: VecDeque<GatewayCommand>,
    outputs: OutputQueue,
    connections: BTreeMap<ConnectionNumber, ConnectionStreams>,
    retired: BTreeSet<ConnectionNumber>,
    stats: GatewayStats,
    read_buffer: Vec<u8>,
    /// The read in progress was made by the link's own wake, not a packet.
    reading_on_local_wake: bool,
    /// Whole, checked pages in the order they finished, waiting for room in
    /// the queue to the screen; each keeps its page room meanwhile.
    awaiting_hand_over: VecDeque<RequestId>,
    /// Owed outputs the queue to the screen refused, in order, until it has
    /// room; at most `OWED_OUTPUTS_MAX`.
    owed_outputs: VecDeque<GatewayOutput>,
    /// The requests in `stats.publications`, oldest first, so the oldest
    /// counter is forgotten past `REMEMBERED_ENDED_REQUESTS`.
    publication_order: VecDeque<RequestId>,
}

impl GatewayLink {
    /// A gateway and the shim's end of its output queue.
    pub fn new(clock: Arc<dyn LinkClock>, controls: NegativeControls) -> (Self, GatewayOutputs) {
        let (outputs, receiver) = output_queue();
        let link = Self {
            clock,
            controls: controls.effective(),
            version: CURRENT_WIRE_VERSION,
            connection: ConnectionMachine::new(),
            pages: PageTable::new(),
            requests: BTreeMap::new(),
            paused_pages: BTreeSet::new(),
            follow: None,
            focus: None,
            commands: VecDeque::new(),
            outputs,
            connections: BTreeMap::new(),
            retired: BTreeSet::new(),
            stats: GatewayStats::default(),
            read_buffer: vec![0; READ_CHUNK],
            reading_on_local_wake: false,
            awaiting_hand_over: VecDeque::new(),
            owed_outputs: VecDeque::new(),
            publication_order: VecDeque::new(),
        };
        (link, receiver)
    }

    /// Speak another wire version (V6: a gateway the daemon does not serve).
    pub fn set_wire_version(&mut self, version: WireVersion) {
        self.version = version;
    }

    /// True once this connection was lost or abandoned: its transport
    /// should be closed (M5: the next dial waits for the old one to close).
    pub fn is_retired(&self, number: ConnectionNumber) -> bool {
        // A build without the fence keeps the old connection open.
        !self.controls.without_reconnect_fence && self.retired.contains(&number)
    }

    pub fn stats(&self) -> &GatewayStats {
        &self.stats
    }

    pub fn current_connection(&self) -> Option<ConnectionNumber> {
        self.connection.current()
    }

    pub fn push_command(&mut self, command: GatewayCommand) {
        self.commands.push_back(command);
    }

    /// Queues an output for the screen. An owed output goes behind any owed
    /// output already held, and is held if the queue refuses it, so none is
    /// lost and they reach the screen in order. Anything else the queue
    /// refuses at its ceiling is dropped and counted.
    fn emit(&mut self, output: GatewayOutput) {
        self.flush_owed_outputs();
        if is_owed(&output) && !self.owed_outputs.is_empty() {
            self.hold_owed(output);
            return;
        }
        if let Err(QueueAtCeiling(refused)) = self.outputs.send(output) {
            if is_owed(&refused) {
                self.hold_owed(refused);
            } else {
                self.stats.outputs_dropped_at_ceiling += 1;
            }
        }
    }

    fn hold_owed(&mut self, output: GatewayOutput) {
        if matches!(output, GatewayOutput::ConnectionLost { .. })
            && let Some(held) = self
                .owed_outputs
                .iter_mut()
                .find(|held| matches!(held, GatewayOutput::ConnectionLost { .. }))
        {
            // The newer loss tells the screen everything the older one did.
            *held = output;
            return;
        }
        if self.owed_outputs.len() >= OWED_OUTPUTS_MAX {
            // Unreachable while asks in flight and held floor refusals are
            // capped; the bound holds regardless.
            self.stats.outputs_dropped_at_ceiling += 1;
            return;
        }
        self.owed_outputs.push_back(output);
    }

    /// Moves held owed outputs into the queue, in order, while it has room.
    fn flush_owed_outputs(&mut self) {
        while let Some(held) = self.owed_outputs.pop_front() {
            if let Err(QueueAtCeiling(refused)) = self.outputs.send(held) {
                self.owed_outputs.push_front(refused);
                return;
            }
        }
    }

    /// Hands the screen what the link still owes it (held endings and a
    /// lost connection), as far as the queue has room, with or without a
    /// connection. Through the gateway handle, every output the shim takes
    /// runs it; every turn and read runs it first (R17, R18).
    pub fn deliver_owed_outputs(&mut self) {
        if self.owed_outputs.is_empty() {
            return;
        }
        self.flush_owed_outputs();
        self.update_tracked();
    }

    /// Counts one publication, forgetting the oldest counter past
    /// `REMEMBERED_ENDED_REQUESTS`.
    fn count_publication(&mut self, request: RequestId) {
        let count = self.stats.publications.entry(request).or_insert(0);
        *count += 1;
        if *count == 1 {
            self.publication_order.push_back(request);
            if self.publication_order.len() > REMEMBERED_ENDED_REQUESTS
                && let Some(oldest) = self.publication_order.pop_front()
            {
                self.stats.publications.remove(&oldest);
            }
        }
    }

    /// The request ended: its body and pause are no longer needed.
    fn forget_request(&mut self, request: RequestId) {
        self.requests.remove(&request);
        self.paused_pages.remove(&request);
    }

    /// Room in the queue below its reserve, with nothing owed still held:
    /// what the gateway asks before it takes in more from the daemon.
    fn queue_has_room_for(&self, carried: usize) -> bool {
        self.owed_outputs.is_empty() && self.outputs.has_room_for(carried)
    }

    /// Asks not yet ended plus endings not yet in the queue to the screen.
    fn page_asks_in_flight(&self) -> usize {
        let endings_held = self
            .owed_outputs
            .iter()
            .filter(|held| matches!(held, GatewayOutput::PageEnded { .. }))
            .count();
        self.pages.open_requests().count() + endings_held
    }

    /// `BelowReplayFloor` refusals held, not yet in the queue to the screen.
    fn floor_refusals_held(&self) -> usize {
        self.owed_outputs
            .iter()
            .filter(|held| {
                matches!(
                    held,
                    GatewayOutput::PageAskRefused {
                        reason: PageAskRefusal::BelowReplayFloor,
                        ..
                    }
                )
            })
            .count()
    }

    /// True while commands wait for a turn: an ask held back until the
    /// screen takes the floor refusals already held, and what came after it.
    pub fn has_commands_waiting(&self) -> bool {
        !self.commands.is_empty()
    }

    fn now(&self) -> LinkInstant {
        self.clock.now()
    }

    /// The earliest machine deadline, for the binding's wake.
    pub fn next_deadline(&self) -> Option<LinkInstant> {
        let follow = self
            .follow
            .as_ref()
            .and_then(|follow| follow.machine.next_deadline());
        match (self.pages.next_deadline(), follow) {
            (Some(page), Some(follow)) => Some(page.min(follow)),
            (page, follow) => page.or(follow),
        }
    }

    /// Dial the next connection: only after the old one is closed (M5).
    pub fn dial(&mut self) -> Option<ConnectionNumber> {
        self.flush_owed_outputs();
        self.connection
            .apply(ConnectionEvent::DestinationKnown)
            .ok()?;
        match self.connection.state() {
            ConnectionState::Connecting { number } => Some(number),
            _ => None,
        }
    }

    /// The dial failed or timed out before the handshake.
    pub fn dial_failed(&mut self, number: ConnectionNumber) {
        let _ = self
            .connection
            .apply(ConnectionEvent::DialFailed { number });
    }

    /// The dialled connection finished its handshake: open the control
    /// stream and say hello with the wire version and connection number.
    pub fn established(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
        if self
            .connection
            .apply(ConnectionEvent::Authenticated { number })
            .is_err()
        {
            return;
        }
        let control = first_local_bidi_stream(transport.is_server());
        let mut streams = ConnectionStreams {
            hello: HelloState::Sent,
            next_stream: control + BIDI_STREAM_STEP,
            streams: BTreeMap::new(),
            outbound: BTreeMap::new(),
            shutdowns: Vec::new(),
        };
        streams
            .streams
            .insert(control, GatewayStream::Control(LinkFrameDecoder::new()));
        transport.set_urgency(control, OfferClass::Control.quiche_urgency());
        self.connections.insert(number, streams);
        self.queue_frames(
            number,
            control,
            &[
                LinkMessage::StreamOpen(StreamHeader {
                    application: ApplicationTag::Sessions,
                    kind: StreamKind::Control,
                }),
                LinkMessage::Hello,
            ],
            false,
        );
        let now = self.now();
        let controls = self.controls;
        if let Some(follow) = self.follow.as_mut() {
            let effect = follow.machine.on_connected();
            // The two wrong builds V6 forces to fail: each takes a stale
            // position as if it were a new witnessed baseline.
            let wrong_position = if controls.resume_from_daemon_position {
                Some(follow.machine.last_handed())
            } else if controls.resume_from_pre_loss_witness {
                Some(follow.machine.witnessed())
            } else {
                None
            };
            match wrong_position {
                Some(position) => {
                    let history = follow.machine.history();
                    let effect = follow.machine.on_baseline_witnessed(history, position, now);
                    self.follow_effect(effect);
                }
                None => self.emit(GatewayOutput::Follow(effect)),
            }
        }
    }

    /// The connection closed, went idle or was abandoned.
    pub fn lost(&mut self, number: ConnectionNumber) {
        if self.connection.current() != Some(number) {
            return;
        }
        let _ = self.connection.apply(ConnectionEvent::Lost { number });
        let _ = self.connection.apply(ConnectionEvent::OldClosed { number });
        self.retired.insert(number);
        // A checked page this connection delivered and the screen had no
        // room for yet is let go and asked again: it never leaves under the
        // next connection's number (R33).
        self.pages.link_lost(number);
        let pages = &self.pages;
        self.awaiting_hand_over
            .retain(|request| pages.checked_page_bytes(*request).is_some());
        if let Some(follow) = self.follow.as_mut() {
            follow.machine.on_link_lost();
            follow.stream = None;
            follow.pending_open = None;
        }
        self.emit(GatewayOutput::ConnectionLost { connection: number });
        if !self.controls.without_reconnect_fence {
            self.connections.remove(&number);
        }
    }

    fn queue_frames(
        &mut self,
        number: ConnectionNumber,
        stream_id: u64,
        messages: &[LinkMessage],
        fin: bool,
    ) {
        let version = self.version;
        let Some(streams) = self.connections.get_mut(&number) else {
            return;
        };
        let (bytes, finish) = streams
            .outbound
            .entry(stream_id)
            .or_insert_with(|| (VecDeque::new(), false));
        for message in messages {
            let frame = LinkFrame {
                version,
                connection: number,
                message: message.clone(),
            };
            if let Ok(encoded) = encode_link_frame(&frame) {
                bytes.extend(encoded);
            }
        }
        *finish |= fin;
    }

    fn update_tracked(&mut self) {
        let mut tracked = 0;
        for streams in self.connections.values() {
            for stream in streams.streams.values() {
                tracked += match stream {
                    GatewayStream::Control(decoder) | GatewayStream::Follow { decoder, .. } => {
                        decoder.tracked_bytes()
                    }
                    GatewayStream::Page { reader, .. } => reader.tracked_bytes(),
                    GatewayStream::Abandoned => 0,
                };
            }
            tracked += streams
                .outbound
                .values()
                .map(|(bytes, _)| bytes.len())
                .sum::<usize>();
        }
        tracked += self.pages.handing_over_bytes();
        tracked += self.outputs.queued_bytes();
        tracked += self.owed_outputs.len() * std::mem::size_of::<GatewayOutput>();
        // What is kept about requests: the page machine's records, the open
        // requests' bodies and the publication counters.
        tracked += self.pages.tracked_bytes();
        tracked += self
            .requests
            .values()
            .map(request_body_bytes)
            .sum::<usize>();
        tracked += self.publication_order.len() * PUBLICATION_RECORD_BYTES;
        self.stats.outputs_refused_at_ceiling = self.outputs.refused_at_ceiling();
        self.stats.owed_outputs_waiting = self.owed_outputs.len();
        self.stats.page_request_bodies = self.requests.len();
        self.stats.remembered_page_requests = self.pages.remembered_requests();
        self.stats.tracked_bytes = tracked;
        self.stats.peak_tracked_bytes = self.stats.peak_tracked_bytes.max(tracked);
    }

    /// Reads whatever the transport has. `packet_arrived` is false when a
    /// local wake (room returning) asked for the read.
    pub fn read(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
        packet_arrived: bool,
    ) {
        if packet_arrived {
            self.stats.packet_reads += 1;
        } else {
            self.stats.local_wake_reads += 1;
        }
        self.reading_on_local_wake = !packet_arrived;
        self.flush_owed_outputs();
        let current = self.connection.current() == Some(number);
        if !current && !self.controls.without_reconnect_fence {
            self.drop_stale(transport);
            return;
        }
        for stream_id in transport.readable() {
            self.read_stream(number, stream_id, transport);
        }
        self.update_tracked();
    }

    /// The fence: nothing from an old connection is shown (R33).
    fn drop_stale(&mut self, transport: &mut dyn LinkTransport) {
        for stream_id in transport.readable() {
            loop {
                match transport.stream_recv(stream_id, &mut self.read_buffer) {
                    Ok((0, false)) | Err(_) => break,
                    Ok((_, fin)) => {
                        self.stats.stale_frames_dropped += 1;
                        if fin {
                            break;
                        }
                    }
                }
            }
        }
    }

    fn read_stream(
        &mut self,
        number: ConnectionNumber,
        stream_id: u64,
        transport: &mut dyn LinkTransport,
    ) {
        let page_request = match self
            .connections
            .get(&number)
            .and_then(|streams| streams.streams.get(&stream_id))
        {
            Some(GatewayStream::Page { request, .. }) => Some(*request),
            Some(GatewayStream::Follow { .. }) => {
                if self.follow.as_ref().is_some_and(|follow| follow.paused) {
                    return;
                }
                None
            }
            Some(_) => None,
            None => {
                // A stream we never opened: refuse it by shutting it.
                transport.shutdown_read(stream_id);
                return;
            }
        };
        let stream = self
            .connections
            .get(&number)
            .and_then(|streams| streams.streams.get(&stream_id));
        let follow_stream = matches!(stream, Some(GatewayStream::Follow { .. }));
        let control_stream = matches!(stream, Some(GatewayStream::Control(_)));
        loop {
            if let Some(request) = page_request
                && self.paused_pages.contains(&request)
            {
                // A stalled consumer: leave the bytes in the transport so its
                // window, not our memory, holds the sender back.
                return;
            }
            if follow_stream && !self.queue_has_room_for(MAX_LINK_BODY_BYTES) {
                // The screen is not taking what is queued: live text stays in
                // the transport, whose window holds the daemon back, until
                // there is room for one more whole frame (R14).
                return;
            }
            if control_stream && !self.queue_has_room_for(CONTROL_READ_OUTPUT_BYTES) {
                // The same for the control stream: one read can queue at
                // most a hello answer and a refused frame, and the daemon can
                // repeat both, so it waits in the transport too (R14).
                return;
            }
            let (len, fin) = match transport.stream_recv(stream_id, &mut self.read_buffer) {
                Ok(read) => read,
                Err(TransportError::Done) => return,
                Err(TransportError::Reset) => {
                    self.stream_reset(number, stream_id);
                    return;
                }
                Err(_) => return,
            };
            if page_request.is_some()
                && len > 0
                && self.reading_on_local_wake
                && self.stats.first_local_wake_page_read.is_none()
            {
                self.stats.first_local_wake_page_read = Some(LocalWakePageRead {
                    at: self.now(),
                    packet_reads_before: self.stats.packet_reads,
                });
            }
            let bytes = self.read_buffer[..len].to_vec();
            self.stream_bytes(number, stream_id, &bytes);
            if fin {
                self.stream_finished(number, stream_id);
                return;
            }
            if len == 0 {
                return;
            }
        }
    }

    fn stream_bytes(&mut self, number: ConnectionNumber, stream_id: u64, bytes: &[u8]) {
        let now = self.now();
        let decoded = match self
            .connections
            .get_mut(&number)
            .and_then(|streams| streams.streams.get_mut(&stream_id))
        {
            Some(GatewayStream::Control(decoder)) => Decoded::Control(decoder.feed(bytes)),
            Some(GatewayStream::Follow { decoder, .. }) => Decoded::Follow(decoder.feed(bytes)),
            Some(GatewayStream::Page { reader, .. }) => {
                let verdict = reader.on_bytes(bytes);
                Decoded::Page(verdict, reader.take_stale_frames_dropped())
            }
            Some(GatewayStream::Abandoned) | None => Decoded::Nothing,
        };
        let stream = StreamRef {
            connection: number,
            stream_id,
        };
        match decoded {
            Decoded::Control(Ok(frames)) => {
                for frame in frames {
                    self.control_frame(number, frame);
                }
            }
            Decoded::Follow(Ok(frames)) => {
                for frame in frames {
                    let ending = matches!(frame.message, LinkMessage::FollowEnd(_));
                    // Only an ending the current attempt accepted ends the
                    // stream: a dropped one leaves a later bare finish to
                    // count as a lost connection (R17).
                    let accepted = self.follow_frame(number, stream_id, frame);
                    if ending
                        && accepted
                        && let Some(GatewayStream::Follow { ended, .. }) = self
                            .connections
                            .get_mut(&number)
                            .and_then(|streams| streams.streams.get_mut(&stream_id))
                    {
                        *ended = true;
                    }
                }
            }
            Decoded::Page(Ok(()), stale) => {
                self.stats.stale_frames_dropped += stale;
                self.pages.part_arrived(stream, bytes.len(), now);
            }
            Decoded::Page(Err(error), stale) => {
                self.stats.stale_frames_dropped += stale;
                // Nothing of a page that fails its check is shown.
                if let Some(streams) = self.connections.get_mut(&number) {
                    streams.streams.insert(stream_id, GatewayStream::Abandoned);
                    streams.shutdowns.push(stream_id);
                }
                let effects = self.pages.stream_finished(stream, Err(error.clone()), now);
                self.emit(GatewayOutput::FrameRefused(error));
                self.page_effects(number, effects);
            }
            Decoded::Control(Err(error)) | Decoded::Follow(Err(error)) => {
                self.emit(GatewayOutput::FrameRefused(error));
            }
            Decoded::Nothing => {}
        }
    }

    fn control_frame(&mut self, number: ConnectionNumber, frame: LinkFrame) {
        if frame.connection != number {
            self.stats.stale_frames_dropped += 1;
            return;
        }
        let output = {
            let Some(streams) = self.connections.get_mut(&number) else {
                return;
            };
            // The screen hears the hello's answer once per connection: a
            // repeat from the daemon changes nothing and queues nothing (R14).
            match (frame.message, streams.hello) {
                (LinkMessage::HelloAccepted, HelloState::Sent) => {
                    streams.hello = HelloState::Accepted;
                    Some(GatewayOutput::HelloAccepted { connection: number })
                }
                (LinkMessage::ControlRefused(refusal), HelloState::Sent | HelloState::Accepted) => {
                    streams.hello = HelloState::Refused;
                    Some(GatewayOutput::ControlRefused(refusal))
                }
                _ => None,
            }
        };
        if let Some(output) = output {
            self.emit(output);
        }
    }

    /// Applies one follow frame if it belongs to the follow's current
    /// attempt: this connection, named by the frame, and the stream the
    /// attempt opened. Anything else is dropped and counted. Returns whether
    /// the frame was applied.
    fn follow_frame(&mut self, number: ConnectionNumber, stream_id: u64, frame: LinkFrame) -> bool {
        let now = self.now();
        let current = self.connection.current() == Some(number);
        let attempt_stream = self.follow.as_ref().and_then(|follow| follow.stream);
        if frame.connection != number || !current || attempt_stream != Some((number, stream_id)) {
            self.stats.stale_frames_dropped += 1;
            return false;
        }
        let Some(follow) = self.follow.as_mut() else {
            return false;
        };
        match frame.message {
            LinkMessage::FollowEvent(event) => {
                let effect = follow.machine.on_event(event.event, event.frame_count);
                if let FollowEffect::HandOn(handed) = effect {
                    self.emit(GatewayOutput::LiveEvent {
                        event: handed,
                        frame: event.frame,
                    });
                } else {
                    self.follow_effect(effect);
                }
            }
            LinkMessage::FollowEnd(end) => {
                let effect = follow.machine.on_follow_end(end, now);
                self.emit(GatewayOutput::FollowEnded(end));
                self.follow_effect(effect);
            }
            _ => {}
        }
        true
    }

    fn follow_effect(&mut self, effect: FollowEffect) {
        let open = match effect {
            FollowEffect::OpenAttempt(FollowStart::After { position }) => Some(position),
            FollowEffect::RereadStretch { after } => Some(after),
            _ => None,
        };
        if let (Some(position), Some(follow)) = (open, self.follow.as_mut()) {
            follow.pending_open = Some(position);
        }
        self.emit(GatewayOutput::Follow(effect));
    }

    fn stream_reset(&mut self, number: ConnectionNumber, stream_id: u64) {
        let removed = self
            .connections
            .get_mut(&number)
            .and_then(|streams| streams.streams.remove(&stream_id));
        let stream = StreamRef {
            connection: number,
            stream_id,
        };
        match removed {
            Some(GatewayStream::Page { reader, .. }) => {
                let now = self.now();
                let effects = self
                    .pages
                    .stream_finished(stream, Err(reader.on_reset()), now);
                self.page_effects(number, effects);
            }
            Some(GatewayStream::Abandoned) => {
                self.pages.stream_gone(stream);
            }
            Some(GatewayStream::Follow { ended: false, .. }) => {
                // A follow stream that closes with no ending is a lost
                // connection, never a follow ending (R17).
                self.push_command(GatewayCommand::AbandonConnection);
            }
            Some(GatewayStream::Follow { ended: true, .. })
            | Some(GatewayStream::Control(_))
            | None => {}
        }
    }

    fn stream_finished(&mut self, number: ConnectionNumber, stream_id: u64) {
        let removed = self
            .connections
            .get_mut(&number)
            .and_then(|streams| streams.streams.remove(&stream_id));
        let stream = StreamRef {
            connection: number,
            stream_id,
        };
        match removed {
            Some(GatewayStream::Page { request, reader }) => {
                let checked = reader.on_fin();
                if self.connection.current() != Some(number) {
                    // Only a build without the fence gets here: it publishes
                    // the old connection's completion a second time.
                    if let Ok(page) = checked {
                        self.count_publication(request);
                        self.emit(GatewayOutput::PagePublished {
                            request,
                            connection: number,
                            page,
                        });
                    }
                    return;
                }
                // The completion decision reads the clock: an answer that
                // became readable at or after the deadline is never shown,
                // even before this turn's tick (R18).
                let now = self.now();
                let effects = self.pages.stream_finished(stream, checked, now);
                self.page_effects(number, effects);
                if self.pages.checked_page_bytes(request).is_some() {
                    self.awaiting_hand_over.push_back(request);
                }
                self.hand_over_waiting_pages(number);
            }
            Some(GatewayStream::Abandoned) => {
                self.pages.stream_gone(stream);
            }
            Some(GatewayStream::Follow { ended: false, .. }) => {
                // Finished with no ending: a lost connection (R17).
                self.push_command(GatewayCommand::AbandonConnection);
            }
            Some(GatewayStream::Follow { ended: true, .. })
            | Some(GatewayStream::Control(_))
            | None => {}
        }
    }

    /// Hands checked pages on, in the order they finished, while the queue
    /// to the screen has room for each. A page that does not fit waits in
    /// its own room, which keeps further pages from starting, so the
    /// gateway stays within its limit however long the screen stops reading
    /// (R14). A page cancelled, expired or let go with its connection while
    /// waiting leaves the line; one whose turn comes at its deadline ends
    /// unshown (R18).
    fn hand_over_waiting_pages(&mut self, number: ConnectionNumber) {
        let now = self.now();
        while let Some(&request) = self.awaiting_hand_over.front() {
            match self.pages.checked_page_bytes(request) {
                None => {
                    self.awaiting_hand_over.pop_front();
                }
                Some(bytes) if self.queue_has_room_for(bytes) => {
                    self.awaiting_hand_over.pop_front();
                    let effects = self.pages.hand_over(request, now);
                    self.page_effects(number, effects);
                }
                Some(_) => return,
            }
        }
    }

    fn page_effects(&mut self, number: ConnectionNumber, effects: Vec<PageEffect>) {
        for effect in effects {
            match effect {
                PageEffect::Publish { request, page } => {
                    self.count_publication(request);
                    self.forget_request(request);
                    self.emit(GatewayOutput::PagePublished {
                        request,
                        connection: number,
                        page,
                    });
                }
                PageEffect::Ended { request, end } => {
                    self.forget_request(request);
                    self.emit(GatewayOutput::PageEnded { request, end });
                }
                PageEffect::ShutdownRead(stream) => {
                    if let Some(streams) = self.connections.get_mut(&stream.connection) {
                        streams
                            .streams
                            .insert(stream.stream_id, GatewayStream::Abandoned);
                        streams.shutdowns.push(stream.stream_id);
                    }
                }
                PageEffect::ConnectionStuck => {
                    self.push_command(GatewayCommand::AbandonConnection);
                }
                PageEffect::AskRefused { request, reason } => {
                    self.emit(GatewayOutput::PageAskRefused { request, reason });
                }
                PageEffect::Accepted | PageEffect::Refused => {}
            }
        }
    }

    /// One turn on the current connection: commands, starts, writes,
    /// shutdowns, released streams and the clock. `local_wake` is true when
    /// this turn was woken locally (no packet); the adapter's own wake then
    /// reads streams whose room has returned (A11).
    pub fn turn(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
        local_wake: bool,
    ) {
        // What the link still owes the screen goes first, before anything
        // new is read, handed on or ended this turn, and even on a turn for
        // a connection already lost: a held loss or ending never waits for
        // the next connection (R17, R18).
        self.deliver_owed_outputs();
        if self.connection.current() != Some(number) {
            return;
        }
        self.run_commands(number);
        if self.connection.current() != Some(number) {
            // A command in this turn retired the connection: nothing more
            // starts on it (M5), and what it had already delivered is
            // dropped and counted before the binding closes it (R33).
            if !self.controls.without_reconnect_fence {
                self.drop_stale(transport);
            }
            self.update_tracked();
            return;
        }
        if local_wake && !self.controls.without_local_wake {
            self.read(number, transport, false);
        }
        // Deadlines first: a waiting page whose deadline has come ends here
        // and is never handed on below (R18).
        self.tick(number);
        self.hand_over_waiting_pages(number);
        self.start_pages(number, transport);
        self.open_follow(number, transport);
        self.apply_shutdowns(number, transport);
        self.release_gone_streams(number, transport);
        self.flush(number, transport);
        self.update_tracked();
    }

    fn run_commands(&mut self, number: ConnectionNumber) {
        let now = self.now();
        while let Some(command) = self.commands.pop_front() {
            match command {
                GatewayCommand::RequestPage(request) => {
                    let id = request.request_id;
                    // The number is classified before the asks in flight
                    // are counted: a replay stays silent and a number at the
                    // floor is told why, however many asks are in flight.
                    match self.pages.classify_ask(id) {
                        AskClass::AtOrBelowFloor
                            if self.floor_refusals_held() >= HELD_FLOOR_REFUSALS_MAX =>
                        {
                            // Its refusal is owed and the most are already
                            // held: the ask and every command after it wait
                            // until the screen takes them (R14, R17).
                            self.commands
                                .push_front(GatewayCommand::RequestPage(request));
                            return;
                        }
                        AskClass::Fresh
                            if self.page_asks_in_flight() >= GATEWAY_PAGE_ASKS_IN_FLIGHT =>
                        {
                            // Not taken, so it is owed no ending: the endings
                            // the link holds stay bounded (R14).
                            self.emit(GatewayOutput::PageAskRefused {
                                request: id,
                                reason: PageAskRefusal::AsksInFlight,
                            });
                            continue;
                        }
                        AskClass::Fresh | AskClass::Replay | AskClass::AtOrBelowFloor => {}
                    }
                    let kind = match request.query {
                        PageQuery::History { .. } => PageKind::History,
                        PageQuery::Search { .. } => PageKind::Search,
                        PageQuery::Inspect { .. } => PageKind::Inspect,
                    };
                    let effects = self.pages.ask(id, kind, now);
                    // Only an accepted ask installs its body: a refused
                    // duplicate never replaces what a retry replays (R9),
                    // and an ask refused with a reason opens nothing.
                    if effects.last() == Some(&PageEffect::Accepted) {
                        self.requests.insert(id, request);
                    }
                    self.page_effects(number, effects);
                }
                GatewayCommand::CancelPage(id) => {
                    let effects = self.pages.cancel(id, now);
                    self.page_effects(number, effects);
                }
                GatewayCommand::OpenFollow {
                    session,
                    after,
                    focus,
                } => {
                    let (machine, effect) =
                        FollowMachine::after_baseline(session.history, after, now);
                    // The follow it replaces, for this session or another,
                    // lets go of its stream now: nothing more from it reaches
                    // the new follow (one live, one closing).
                    if let Some(old) = self.follow.take() {
                        self.retire_follow_stream(old.stream);
                    }
                    self.follow = Some(GatewayFollow {
                        session,
                        focus,
                        machine,
                        stream: None,
                        paused: false,
                        pending_open: None,
                    });
                    self.follow_effect(effect);
                }
                GatewayCommand::Switch(focus) => {
                    self.focus = Some(focus.clone());
                    let control = self.connections.get(&number).and_then(|streams| {
                        streams.streams.iter().find_map(|(id, stream)| {
                            matches!(stream, GatewayStream::Control(_)).then_some(*id)
                        })
                    });
                    if let Some(control) = control {
                        self.queue_frames(number, control, &[LinkMessage::Switch(focus)], false);
                    }
                }
                GatewayCommand::PausePageReading(id) => {
                    self.paused_pages.insert(id);
                }
                GatewayCommand::ResumePageReading(id) => {
                    self.paused_pages.remove(&id);
                }
                GatewayCommand::PauseFollowReading => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.paused = true;
                    }
                }
                GatewayCommand::ResumeFollowReading => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.paused = false;
                    }
                }
                GatewayCommand::Witness(answer) => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.machine.on_witness(answer);
                    }
                }
                GatewayCommand::ReportLost => {
                    if let Some(follow) = self.follow.as_mut() {
                        follow.machine.on_report_lost();
                    }
                }
                GatewayCommand::BaselineWitnessed { history, cut } => {
                    if let Some(follow) = self.follow.as_mut() {
                        let effect = follow.machine.on_baseline_witnessed(history, cut, now);
                        self.follow_effect(effect);
                    }
                }
                GatewayCommand::AbandonConnection => {
                    self.lost(number);
                    return;
                }
            }
        }
    }

    fn hello_accepted(&self, number: ConnectionNumber) -> bool {
        self.connections
            .get(&number)
            .is_some_and(|streams| streams.hello == HelloState::Accepted)
    }

    fn allocate_stream(&mut self, number: ConnectionNumber) -> Option<u64> {
        let streams = self.connections.get_mut(&number)?;
        let stream_id = streams.next_stream;
        streams.next_stream += BIDI_STREAM_STEP;
        Some(stream_id)
    }

    fn class_for(&self, session: &SessionRef) -> OfferClass {
        let on_screen = self
            .focus
            .as_ref()
            .is_some_and(|focus| &focus.session == session);
        OfferClass::for_stream(StreamKind::Page, on_screen)
    }

    fn start_pages(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
        // No new page is asked of the daemon while the screen is still owed
        // an output: the link takes in nothing new until it has caught up.
        if !self.hello_accepted(number) || !self.owed_outputs.is_empty() {
            return;
        }
        let now = self.now();
        while let Some(id) = self.pages.next_startable(transport.peer_streams_left()) {
            let Some(request) = self.requests.get(&id).cloned() else {
                return;
            };
            let Some(stream_id) = self.allocate_stream(number) else {
                return;
            };
            let stream = StreamRef {
                connection: number,
                stream_id,
            };
            if self
                .pages
                .start_reading(id, stream, transport.peer_streams_left(), now)
                .is_err()
            {
                return;
            }
            transport.set_urgency(stream_id, self.class_for(&request.session).quiche_urgency());
            if let Some(streams) = self.connections.get_mut(&number) {
                streams.streams.insert(
                    stream_id,
                    GatewayStream::Page {
                        request: id,
                        reader: PageStreamReader::new(number),
                    },
                );
            }
            self.queue_frames(
                number,
                stream_id,
                &[
                    LinkMessage::StreamOpen(StreamHeader {
                        application: ApplicationTag::Sessions,
                        kind: StreamKind::Page,
                    }),
                    LinkMessage::PageRequest(request),
                ],
                true,
            );
        }
    }

    /// A follow stream no attempt owns any more: it leaves the connection's
    /// streams, so its bytes never reach a follow, and is shut for reading.
    fn retire_follow_stream(&mut self, stream: Option<(ConnectionNumber, u64)>) {
        if let Some((number, stream_id)) = stream
            && let Some(streams) = self.connections.get_mut(&number)
        {
            streams.streams.remove(&stream_id);
            streams.shutdowns.push(stream_id);
        }
    }

    fn open_follow(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
        if !self.hello_accepted(number) || transport.peer_streams_left() == 0 {
            return;
        }
        let now = self.now();
        let Some(follow) = self.follow.as_mut() else {
            return;
        };
        let Some(position) = follow.pending_open.take() else {
            return;
        };
        let request = FollowRequest {
            session: follow.session.clone(),
            start: FollowStart::After { position },
            focus: follow.focus.clone(),
        };
        let old_stream = follow.stream.take();
        let rereading = matches!(
            follow.machine.state(),
            agentstudio_link_core::FollowState::Repairing { .. }
        );
        if rereading {
            follow.machine.on_reread_open(now);
        }
        let session = follow.session.clone();
        self.retire_follow_stream(old_stream);
        let Some(stream_id) = self.allocate_stream(number) else {
            return;
        };
        if let Some(follow) = self.follow.as_mut() {
            follow.stream = Some((number, stream_id));
        }
        let on_screen = self
            .focus
            .as_ref()
            .is_some_and(|focus| focus.session == session);
        transport.set_urgency(
            stream_id,
            OfferClass::for_stream(StreamKind::LiveFollow, on_screen).quiche_urgency(),
        );
        if let Some(streams) = self.connections.get_mut(&number) {
            streams.streams.insert(
                stream_id,
                GatewayStream::Follow {
                    decoder: LinkFrameDecoder::new(),
                    ended: false,
                },
            );
        }
        self.queue_frames(
            number,
            stream_id,
            &[
                LinkMessage::StreamOpen(StreamHeader {
                    application: ApplicationTag::Sessions,
                    kind: StreamKind::LiveFollow,
                }),
                LinkMessage::FollowRequest(request),
            ],
            true,
        );
    }

    /// Shuts cancelled streams for reading at once: our buffers are freed
    /// now, not when the peer next sends (R9).
    fn apply_shutdowns(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
        let Some(streams) = self.connections.get_mut(&number) else {
            return;
        };
        for stream_id in std::mem::take(&mut streams.shutdowns) {
            transport.shutdown_read(stream_id);
            streams.outbound.remove(&stream_id);
        }
    }

    fn release_gone_streams(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) {
        let gone: Vec<u64> = self
            .connections
            .get(&number)
            .map(|streams| {
                streams
                    .streams
                    .iter()
                    .filter(|(id, stream)| {
                        matches!(stream, GatewayStream::Abandoned) && transport.stream_gone(**id)
                    })
                    .map(|(id, _)| *id)
                    .collect()
            })
            .unwrap_or_default();
        for stream_id in gone {
            if let Some(streams) = self.connections.get_mut(&number) {
                streams.streams.remove(&stream_id);
            }
            self.pages.stream_gone(StreamRef {
                connection: number,
                stream_id,
            });
        }
    }

    fn flush(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
        let Some(streams) = self.connections.get_mut(&number) else {
            return;
        };
        let mut finished = Vec::new();
        for (stream_id, (bytes, fin)) in streams.outbound.iter_mut() {
            while !bytes.is_empty() {
                let (front, _) = bytes.as_slices();
                match transport.stream_send(*stream_id, front, false) {
                    Ok(0) | Err(_) => break,
                    Ok(sent) => {
                        bytes.drain(..sent);
                    }
                }
            }
            if bytes.is_empty() {
                if *fin && transport.stream_send(*stream_id, &[], true).is_err() {
                    continue;
                }
                finished.push(*stream_id);
            }
        }
        for stream_id in finished {
            streams.outbound.remove(&stream_id);
        }
    }

    fn tick(&mut self, number: ConnectionNumber) {
        let now = self.now();
        let effects = self.pages.on_tick(now);
        self.page_effects(number, effects);
        let effect = self
            .follow
            .as_mut()
            .and_then(|follow| follow.machine.on_tick(now));
        if let Some(effect) = effect {
            if effect == FollowEffect::AttemptSilent {
                self.push_command(GatewayCommand::AbandonConnection);
            }
            self.follow_effect(effect);
        }
    }
}
