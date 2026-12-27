//! The gateway side of the link (M9 with M5, M6, M7): it opens every stream,
//! one per page-kind request and one per follow (D13), drives the
//! connection, page and follow machines, and lets only the current
//! connection's data through (R33).
//!
//! Sans-I/O: the transport binding calls `read` and `turn` with the
//! connection they serve; commands arrive in a queue; outputs leave on a
//! channel. The machines outlive any one connection, so a page asked before
//! a loss is read again on the next connection within its own deadline.
//!
//! This module holds the link's state, what it hands the screen and how it
//! holds what it owes it; `gateway_link_commands` acts on what the link is
//! told each turn, `gateway_link_io` reads from and writes to the transport,
//! `gateway_stream_endings` handles each stream's end, and
//! `gateway_command_streams` carries command calls up (M4).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use agentstudio_link_core::{
    ConnectionMachine, FollowMachine, LinkInstant, PageAskRefusal, PageTable,
};
use agentstudio_link_wire::{
    CURRENT_WIRE_VERSION, ConnectionNumber, EventNumber, FramingError, LinkFrame, LinkFrameDecoder,
    LinkMessage, PageQuery, PageRequest, PageStreamReader, RequestId, ScreenFocus, SessionRef,
    WireVersion, WorkspaceTicketBytes, encode_link_frame,
};
pub use gateway_command_streams::{COMMAND_SENDS_HELD_MAX, command_stream_urgency};
use gateway_command_streams::{UpwardSend, owed_output_bytes};
use gateway_link_control::TicketPresentation;

use agentstudio_link_core::ended_ids::FORGOTTEN_ID_RANGES_MAX_BYTES;
use agentstudio_link_core::page_table::{
    ABANDONED_STREAM_RECORD_BYTES, ENDED_REQUEST_RECORD_BYTES, OPEN_REQUEST_RECORD_BYTES,
    REMEMBERED_ENDED_REQUESTS,
};
use agentstudio_link_wire::wire_limits::{
    GATEWAY_OUTPUT_QUEUE_BYTES, GATEWAY_OUTPUT_RESERVE_BYTES, GATEWAY_PAGE_ASKS_IN_FLIGHT,
    GATEWAY_TRACKED_MEMORY_BYTES, MAX_LINK_BODY_BYTES, PAGE_ABANDONING_SLOTS, PAGE_READING_SLOTS,
    PAGE_ROOM_BYTES,
};
use agentstudio_link_wire::wire_messages::{
    MAX_ROUTER_CALL_ARGUMENTS_BYTES, MAX_SEARCH_TEXT_BYTES, MAX_SESSION_ID_BYTES,
};

use crate::link_clock::LinkClock;
use crate::negative_controls::NegativeControls;
use crate::output_queue::{GatewayOutputs, OutputQueue, QueueAtCeiling, output_queue};
use crate::shim_messages::{GatewayCommand, GatewayOutput};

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
    /// Pages whose streams are being read now.
    pub pages_reading: usize,
    /// Checked pages holding their room until the queue to the screen has
    /// room for them (R14).
    pub pages_waiting_for_the_screen: usize,
    /// Page streams whose ending frame has been read, finished or not.
    pub page_endings_read: u64,
    pub local_wake_reads: u64,
    pub packet_reads: u64,
    /// The first read that took page bytes with no packet behind it (A11).
    pub first_local_wake_page_read: Option<LocalWakePageRead>,
    /// Introduced dials started: each passed the directory check first.
    pub introduced_dials: u64,
    /// Open command streams let go because the shim waits for them no more.
    pub command_calls_retired: u64,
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
    /// One command call's or piece's stream (M4): its slot is held until
    /// the stream ends, its reply handed on once.
    Command {
        request: RequestId,
        decoder: LinkFrameDecoder,
        answered: bool,
    },
    Abandoned,
    /// A command stream the shim waits no longer for, shut for reading: it
    /// keeps its slot until the daemon has let go of it too (the stream is
    /// gone), so the next command stream never meets a lane the daemon
    /// still holds. Nothing of it is handed on.
    RetiredCommand,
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
    /// Where the connection's workspace ticket stands; reads start only
    /// once it admits them.
    ticket: TicketPresentation,
    next_stream: u64,
    streams: BTreeMap<u64, GatewayStream>,
    outbound: BTreeMap<u64, (VecDeque<u8>, bool)>,
    shutdowns: Vec<u64>,
    /// Command calls and pieces waiting for a free upward slot, sent most
    /// urgent first (R49); at most `COMMAND_SENDS_HELD_MAX`.
    waiting_commands: VecDeque<UpwardSend>,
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
    Command(Result<Vec<LinkFrame>, FramingError>),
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
/// one more waits, with the page asks behind it, until the screen takes what
/// is held (R14, R17); every other command, a cancel of a page already asked
/// above all, goes on at once (R9, R13).
pub const HELD_FLOOR_REFUSALS_MAX: usize = GATEWAY_PAGE_ASKS_IN_FLIGHT;

/// A page command held back, in the shim's order, while an ask at the
/// replay floor waits for room among the floor refusals held.
#[derive(Debug)]
enum HeldPageCommand {
    Ask(PageRequest),
    /// A cancel of an ask still held: it keeps its place after that ask,
    /// which has opened nothing yet, so nothing waits to be released.
    Cancel(RequestId),
}

/// The most owed outputs held at once: one ending per ask in flight (an ask
/// counts as in flight until its ending is in the queue), the floor
/// refusals held, one ending per command send the link holds, and one lost
/// connection, since a newer loss replaces an older one still held.
pub const OWED_OUTPUTS_MAX: usize =
    GATEWAY_PAGE_ASKS_IN_FLIGHT + HELD_FLOOR_REFUSALS_MAX + COMMAND_SENDS_HELD_MAX + 1;

// Every owed output held at once fits the queue's reserve once the screen
// reads again, and in A6's 3 MiB beside the page rooms, one live frame and a
// full queue.
const _: () = assert!(
    OWED_OUTPUTS_MAX * std::mem::size_of::<GatewayOutput>() <= GATEWAY_OUTPUT_RESERVE_BYTES
);
/// Tracked memory per kept request body at its largest: its map entry,
/// twice over for the map's nodes, plus its session names and its search
/// text or Router call arguments, whichever it carries.
const REQUEST_BODY_RECORD_MAX_BYTES: usize = 2
    * (std::mem::size_of::<RequestId>() + std::mem::size_of::<PageRequest>())
    + 2 * MAX_SESSION_ID_BYTES
    + if MAX_ROUTER_CALL_ARGUMENTS_BYTES > MAX_SEARCH_TEXT_BYTES {
        MAX_ROUTER_CALL_ARGUMENTS_BYTES
    } else {
        MAX_SEARCH_TEXT_BYTES
    };
/// Tracked memory per publication counter kept in the stats: its map entry,
/// twice over, and its place in the order the counters are forgotten in.
const PUBLICATION_RECORD_BYTES: usize = 2
    * (std::mem::size_of::<RequestId>() + std::mem::size_of::<u32>())
    + std::mem::size_of::<RequestId>();

// A6's 3 MiB holds everything the gateway keeps at its largest: three page
// rooms, one live frame being read, a full queue to the screen, every owed
// output held (endings, floor refusals and a loss), the open asks with their
// bodies, the remembered endings with their publication counters, the
// forgotten request numbers at their cap, and the stopped streams still
// counted. Commands waiting, in the command queue or held behind an ask at
// the floor, are the shim's own input and are not counted here.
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
        PageQuery::RouterCall { arguments, .. } => arguments.as_bytes().len(),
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
            | GatewayOutput::CommandReply { .. }
            | GatewayOutput::CommandStreamFailed { .. }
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
    /// Page asks, and cancels of them, waiting in order behind an ask at the
    /// floor that has no room among the refusals held.
    held_page_commands: VecDeque<HeldPageCommand>,
    outputs: OutputQueue,
    connections: BTreeMap<ConnectionNumber, ConnectionStreams>,
    /// The newest connection lost or abandoned. Numbers only grow and only
    /// the current connection is ever retired, so every number at or below
    /// this one is retired: one number, however many connections came and
    /// went (R14).
    highest_retired: Option<ConnectionNumber>,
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
    /// The ticket the connection being dialled presents after its hello.
    dialling_ticket: Option<(ConnectionNumber, WorkspaceTicketBytes)>,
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
            held_page_commands: VecDeque::new(),
            outputs,
            connections: BTreeMap::new(),
            highest_retired: None,
            stats: GatewayStats::default(),
            read_buffer: vec![0; READ_CHUNK],
            reading_on_local_wake: false,
            awaiting_hand_over: VecDeque::new(),
            owed_outputs: VecDeque::new(),
            publication_order: VecDeque::new(),
            dialling_ticket: None,
        };
        (link, receiver)
    }

    /// Speak another wire version (V6: a gateway the daemon does not serve).
    pub fn wire_version(&self) -> WireVersion {
        self.version
    }
    pub fn set_wire_version(&mut self, version: WireVersion) {
        self.version = version;
    }

    /// True once this connection was lost or abandoned: its transport
    /// should be closed (M5: the next dial waits for the old one to close).
    pub fn is_retired(&self, number: ConnectionNumber) -> bool {
        // A build without the fence keeps the old connection open.
        !self.controls.without_reconnect_fence
            && self
                .highest_retired
                .is_some_and(|retired| number <= retired)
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
    /// screen takes the floor refusals already held, and the page asks after it.
    pub fn has_commands_waiting(&self) -> bool {
        !self.commands.is_empty() || !self.held_page_commands.is_empty()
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
                    GatewayStream::Control(decoder)
                    | GatewayStream::Follow { decoder, .. }
                    | GatewayStream::Command { decoder, .. } => decoder.tracked_bytes(),
                    GatewayStream::Page { reader, .. } => reader.tracked_bytes(),
                    GatewayStream::Abandoned | GatewayStream::RetiredCommand => 0,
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
        tracked += self
            .owed_outputs
            .iter()
            .map(owed_output_bytes)
            .sum::<usize>();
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
        self.stats.pages_reading = self.pages.reading_count();
        self.stats.pages_waiting_for_the_screen = self.awaiting_hand_over.len();
        self.stats.tracked_bytes = tracked;
        self.stats.peak_tracked_bytes = self.stats.peak_tracked_bytes.max(tracked);
    }
}

#[path = "gateway_link_io.rs"]
mod gateway_link_io;

#[path = "gateway_link_commands.rs"]
mod gateway_link_commands;

#[path = "gateway_link_control.rs"]
mod gateway_link_control;

#[path = "gateway_stream_endings.rs"]
mod gateway_stream_endings;

#[path = "gateway_command_streams.rs"]
mod gateway_command_streams;
