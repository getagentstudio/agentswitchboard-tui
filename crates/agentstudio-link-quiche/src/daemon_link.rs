//! The daemon side of the link (M9 with M8): it accepts the gateway's
//! streams, refuses a wire version it does not serve before any read, serves
//! each command stream's one call (M4, `daemon_command_streams`), and lets the
//! offer machine be the only code that chooses what to write.
//!
//! A scripted source stands in for the Router: it answers pages, gives a
//! follow's backlog and counts every read it starts and every read cancelled.
//!
//! This module holds the link's state and how it answers each stream's
//! opening and request; `daemon_link_io` reads from and writes to the
//! transport each turn.

use std::collections::{BTreeMap, BTreeSet};

pub use crate::daemon_commands::DaemonCommand;
pub use crate::daemon_link_stats::{DaemonStats, HistoryWrite, PageFinish};
use crate::daemon_source::UpstreamCancel;
pub use crate::daemon_source::{
    FollowKey, LinkSerial, ReadKey, ScriptedSource, SourceEvent, SourcePage,
};
use crate::link_transport::LinkTransport;
use crate::negative_controls::NegativeControls;
use agentstudio_link_core::OfferMachine;
use agentstudio_link_wire::{
    ApplicationTag, CURRENT_WIRE_VERSION, ConnectionNumber, ControlRefusal, EventNumber, FollowEnd,
    FollowEvent, FollowRequest, FollowStart, LinkFrame, LinkFrameDecoder, LinkMessage, PageRequest,
    RequestId, SessionRef, StreamHeader, StreamKind, StreamRefusal, WireVersion, encode_link_frame,
};
pub(crate) use daemon_ticket_gate::ConnectionTicketGate;

#[derive(Debug)]
enum DaemonStream {
    Opening(LinkFrameDecoder),
    Control(LinkFrameDecoder),
    AwaitingPageRequest(LinkFrameDecoder),
    AwaitingFollowRequest(LinkFrameDecoder),
    /// A command stream before its one call or piece arrived (M4).
    AwaitingCommand(LinkFrameDecoder),
    ServingPage(RequestId),
    ServingFollow,
    /// A command stream whose call is with the source or whose reply is
    /// being written.
    ServingCommand(RequestId),
    Refused,
}

/// Bytes a live lane may hold for a reader that stopped reading before the
/// follow is cut off (R14: the sender's memory stays within its limit).
pub const LIVE_LANE_BOUND_BYTES: usize = 1024 * 1024;

const READ_CHUNK: usize = 16 * 1024;
/// Per-request records the daemon keeps for checks (accepted page bytes,
/// page finishes): the most recent this many.
pub(crate) const PAGE_RECORDS_KEPT: usize = 1024;
/// History writes recorded since the last applied switch: the first this many.
pub(crate) const OFFERED_ORDER_KEPT: usize = 1024;

/// Tracked memory per entry of a map keyed by `K`: the entry, twice over for
/// the map's nodes, as the gateway counts its own records.
const fn map_entry_bytes<K, V>() -> usize {
    2 * (std::mem::size_of::<K>() + std::mem::size_of::<V>())
}

pub struct DaemonLink {
    controls: NegativeControls,
    served_version: WireVersion,
    connection: Option<ConnectionNumber>,
    version_refused: bool,
    offers: OfferMachine,
    streams: BTreeMap<u64, DaemonStream>,
    finish_after_drain: BTreeSet<u64>,
    follow_lanes: BTreeMap<SessionRef, (u64, u64)>,
    page_sessions: BTreeMap<u64, SessionRef>,
    direct_writes: BTreeMap<u64, Vec<u8>>,
    stats: DaemonStats,
    read_buffer: Vec<u8>,
    /// Set when the daemon checks workspace tickets (gw/DEL-08).
    ticket_gate: Option<ConnectionTicketGate>,
    /// This connection's number among the daemon's connections.
    serial: LinkSerial,
    /// Page streams whose source answers later, by `AnswerPage`.
    awaiting_answer: BTreeSet<u64>,
    /// Reads and follows stopped since the source was last told.
    upstream_cancels: Vec<UpstreamCancel>,
    /// Command streams whose source answers later, by `AnswerCommand`.
    awaiting_command: BTreeSet<u64>,
}

impl DaemonLink {
    /// A link that checks the gateway's workspace ticket before any read.
    pub(crate) fn with_ticket_gate(controls: NegativeControls, gate: ConnectionTicketGate) -> Self {
        Self {
            ticket_gate: Some(gate),
            ..Self::new(controls)
        }
    }

    pub fn new(controls: NegativeControls) -> Self {
        let controls = controls.effective();
        let offers = if controls.rank_streams_once_at_open {
            // V9's wrong build: each stream keeps the rank it opened with.
            OfferMachine::ranking_once_at_open()
        } else {
            OfferMachine::new()
        };
        Self {
            ticket_gate: None,
            controls,
            served_version: CURRENT_WIRE_VERSION,
            connection: None,
            version_refused: false,
            offers,
            streams: BTreeMap::new(),
            finish_after_drain: BTreeSet::new(),
            follow_lanes: BTreeMap::new(),
            page_sessions: BTreeMap::new(),
            direct_writes: BTreeMap::new(),
            stats: DaemonStats::default(),
            read_buffer: vec![0; READ_CHUNK],
            serial: LinkSerial(0),
            awaiting_answer: BTreeSet::new(),
            upstream_cancels: Vec::new(),
            awaiting_command: BTreeSet::new(),
        }
    }

    /// The same link, numbered `serial` among the daemon's connections.
    #[must_use]
    pub(crate) fn with_serial(mut self, serial: LinkSerial) -> Self {
        self.serial = serial;
        self
    }

    pub fn stats(&self) -> &DaemonStats {
        &self.stats
    }

    fn encode(&self, message: LinkMessage) -> Vec<u8> {
        let frame = LinkFrame {
            version: self.served_version,
            connection: self.connection.unwrap_or(ConnectionNumber(0)),
            message,
        };
        encode_link_frame(&frame).unwrap_or_default()
    }

    fn update_tracked(&mut self) {
        let decoders: usize = self
            .streams
            .values()
            .map(|stream| match stream {
                DaemonStream::Opening(decoder)
                | DaemonStream::Control(decoder)
                | DaemonStream::AwaitingPageRequest(decoder)
                | DaemonStream::AwaitingFollowRequest(decoder)
                | DaemonStream::AwaitingCommand(decoder) => decoder.tracked_bytes(),
                _ => 0,
            })
            .sum();
        let direct: usize = self.direct_writes.values().map(Vec::len).sum();
        self.stats.streams_held = self.streams.len();
        self.stats.page_sessions_held = self.page_sessions.len();
        let tracked = self.offers.tracked_bytes() + decoders + direct + self.records_bytes();
        self.stats.tracked_bytes = tracked;
        self.stats.peak_tracked_bytes = self.stats.peak_tracked_bytes.max(tracked);
    }

    /// What the daemon keeps about its streams and for checks: each stream
    /// held, its session and lane, the streams finishing, and the bounded
    /// records of writes, accepted bytes and finishes (R14, A6).
    fn records_bytes(&self) -> usize {
        let sessions = |sessions: &mut dyn Iterator<Item = &SessionRef>| -> usize {
            sessions.map(|session| session.session_id.len()).sum()
        };
        self.streams.len() * map_entry_bytes::<u64, DaemonStream>()
            + self.finish_after_drain.len() * map_entry_bytes::<u64, ()>()
            + self.awaiting_command.len() * map_entry_bytes::<u64, ()>()
            + self.page_sessions.len() * map_entry_bytes::<u64, SessionRef>()
            + sessions(&mut self.page_sessions.values())
            + self.follow_lanes.len() * map_entry_bytes::<SessionRef, (u64, u64)>()
            + sessions(&mut self.follow_lanes.keys())
            + self.stats.offered_order.len() * std::mem::size_of::<HistoryWrite>()
            + self.stats.history_bytes_accepted.len() * map_entry_bytes::<RequestId, u64>()
            + self.stats.page_finishes.len() * std::mem::size_of::<PageFinish>()
    }

    /// Records one history write for the switch's order, past the first
    /// `OFFERED_ORDER_KEPT` only as a count.
    fn record_history_write(&mut self, write: HistoryWrite) {
        if self.stats.offered_order.len() < OFFERED_ORDER_KEPT {
            self.stats.offered_order.push(write);
        } else {
            self.stats.history_writes_unrecorded += 1;
        }
    }

    fn refuse_stream(
        &mut self,
        stream_id: u64,
        refusal: StreamRefusal,
        transport: &mut dyn LinkTransport,
    ) {
        let bytes = self.encode(LinkMessage::StreamRefused(refusal));
        let _ = transport.stream_send(stream_id, &bytes, true);
        transport.shutdown_read(stream_id);
        self.streams.insert(stream_id, DaemonStream::Refused);
    }

    fn frame(
        &mut self,
        stream_id: u64,
        frame: LinkFrame,
        transport: &mut dyn LinkTransport,
        source: &mut dyn ScriptedSource,
    ) {
        let hello_done = self.connection.is_some() && !self.version_refused;
        if hello_done
            && (frame.version != self.served_version
                || matches!(&frame.message, LinkMessage::Hello)
                || (self.served_version.0 == 1
                    && match &frame.message {
                        LinkMessage::PageRequest(request) => request.query.requires_v2(),
                        LinkMessage::CommandCall(call) => {
                            call.kind == agentstudio_link_wire::CommandCallKind::SettingsChange
                        }
                        _ => false,
                    }))
        {
            self.refuse_stream(stream_id, StreamRefusal::UnknownApplication, transport);
            return;
        }
        if let Some(connection) = self.connection
            && frame.connection != connection
        {
            // A message naming another connection is dropped (R17).
            self.stats.stale_frames_dropped += 1;
            return;
        }
        let Some(state) = self.streams.remove(&stream_id) else {
            return;
        };
        match (state, frame.message) {
            (DaemonStream::Opening(decoder), LinkMessage::StreamOpen(header)) => {
                self.stream_opened(stream_id, decoder, header, hello_done, transport);
            }
            (DaemonStream::Control(decoder), LinkMessage::Hello) => {
                self.streams
                    .insert(stream_id, DaemonStream::Control(decoder));
                self.hello(stream_id, frame.version, frame.connection, transport);
                if !self.version_refused {
                    source.link_version(self.serial, self.served_version);
                }
            }
            (DaemonStream::Control(decoder), LinkMessage::Switch(focus)) => {
                self.streams
                    .insert(stream_id, DaemonStream::Control(decoder));
                self.apply_focus(&focus, transport);
            }
            (DaemonStream::Control(decoder), LinkMessage::PresentWorkspaceTicket(ticket)) => {
                self.streams
                    .insert(stream_id, DaemonStream::Control(decoder));
                if hello_done {
                    self.present_ticket(stream_id, &ticket);
                }
            }
            (
                DaemonStream::AwaitingPageRequest(_),
                LinkMessage::StartOptions {
                    request_id,
                    arguments,
                },
            ) if hello_done && self.served_version.0 == 2 => {
                let read = ReadKey {
                    link: self.serial,
                    request: request_id,
                };
                let answer = match self.admit_search(stream_id) {
                    Ok(()) => source.start_options_on(read, &arguments, self.admitting_ticket()),
                    Err(end) => SourcePage::ending(end),
                };
                self.streams
                    .insert(stream_id, DaemonStream::ServingPage(request_id));
                if self
                    .offers
                    .open_lane(stream_id, StreamKind::Page, None)
                    .is_ok()
                {
                    if answer.raw_bytes_follow {
                        self.awaiting_answer.insert(stream_id);
                    } else {
                        self.write_page_answer(stream_id, answer);
                    }
                }
            }
            (DaemonStream::AwaitingPageRequest(_), LinkMessage::PageRequest(request)) => {
                self.page_request(stream_id, request, transport, source);
            }
            (DaemonStream::AwaitingFollowRequest(_), LinkMessage::FollowRequest(request)) => {
                self.follow_request(stream_id, request, transport, source);
            }
            (DaemonStream::AwaitingCommand(_), LinkMessage::CommandCall(call)) => {
                self.command_call(stream_id, call, source);
            }
            (DaemonStream::AwaitingCommand(_), LinkMessage::CommandPiece(piece)) => {
                self.command_piece(stream_id, piece, source);
            }
            (state, _) => {
                self.streams.insert(stream_id, state);
            }
        }
    }

    fn stream_opened(
        &mut self,
        stream_id: u64,
        decoder: LinkFrameDecoder,
        header: StreamHeader,
        hello_done: bool,
        transport: &mut dyn LinkTransport,
    ) {
        let ApplicationTag::Sessions = header.application;
        match header.kind {
            StreamKind::Command => {
                self.command_stream_opened(stream_id, decoder, hello_done, transport);
            }
            StreamKind::Control => {
                self.streams
                    .insert(stream_id, DaemonStream::Control(decoder));
                let _ = self.offers.open_lane(stream_id, StreamKind::Control, None);
                transport.set_urgency(stream_id, 0);
            }
            StreamKind::Page | StreamKind::LiveFollow if !hello_done => {
                self.refuse_stream(stream_id, StreamRefusal::BeforeHello, transport);
            }
            StreamKind::Page | StreamKind::LiveFollow if self.ticket_refusal().is_some() => {
                // Refused at once, never queued: no read waits on a ticket.
                if let Some(refusal) = self.ticket_refusal() {
                    self.stats.streams_refused_by_ticket += 1;
                    self.refuse_stream(stream_id, refusal, transport);
                }
            }
            StreamKind::Page => {
                self.streams
                    .insert(stream_id, DaemonStream::AwaitingPageRequest(decoder));
            }
            StreamKind::LiveFollow => {
                self.streams
                    .insert(stream_id, DaemonStream::AwaitingFollowRequest(decoder));
            }
        }
    }

    fn hello(
        &mut self,
        stream_id: u64,
        version: WireVersion,
        connection: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) {
        self.connection = Some(connection);
        let reply = if matches!(version.0, 1 | 2) && !self.version_refused {
            self.served_version = version;
            LinkMessage::HelloAccepted
        } else {
            // Refused on the control stream before any request is taken.
            self.version_refused = true;
            self.stats.refused_versions += 1;
            LinkMessage::ControlRefused(ControlRefusal::UnsupportedVersion {
                offered: version.0,
                served: self.served_version.0,
            })
        };
        let bytes = self.encode(reply);
        self.offers.enqueue(stream_id, bytes);
        let _ = transport;
    }

    fn page_request(
        &mut self,
        stream_id: u64,
        request: PageRequest,
        transport: &mut dyn LinkTransport,
        source: &mut dyn ScriptedSource,
    ) {
        if self.version_refused {
            self.streams.insert(stream_id, DaemonStream::Refused);
            return;
        }
        self.apply_focus(&request.focus, transport);
        let on_screen = self
            .offers
            .applied()
            .is_some_and(|focus| focus.session == request.session);
        transport.set_urgency(
            stream_id,
            agentstudio_link_wire::OfferClass::for_stream(StreamKind::Page, on_screen)
                .quiche_urgency(),
        );
        // Admitted before the source is asked anything: a refused read
        // never reaches the Router.
        let read = ReadKey {
            link: self.serial,
            request: request.request_id,
        };
        let searching = matches!(
            request.query,
            agentstudio_link_wire::PageQuery::RouterCall {
                tool: agentstudio_link_wire::RouterReadTool::Search
                    | agentstudio_link_wire::RouterReadTool::StartOptions,
                ..
            }
        );
        let admitted = if searching {
            self.admit_search(stream_id)
        } else {
            self.admit_read(stream_id, source.session_workspace(&request.session))
        };
        let answer = match admitted {
            Ok(()) => source.read_page_on(read, &request, self.admitting_ticket()),
            Err(end) => SourcePage::ending(end),
        };
        self.streams
            .insert(stream_id, DaemonStream::ServingPage(request.request_id));
        self.page_sessions
            .insert(stream_id, request.session.clone());
        if self
            .offers
            .open_lane(stream_id, StreamKind::Page, Some(request.session.clone()))
            .is_err()
        {
            return;
        }
        if answer.raw_bytes_follow {
            self.awaiting_answer.insert(stream_id);
            return;
        }
        self.write_page_answer(stream_id, answer);
    }

    /// Writes a page's items and ending on its stream and finishes it once
    /// they drain: one frame per item, never split or merged (R5).
    fn write_page_answer(&mut self, stream_id: u64, answer: SourcePage) {
        let mut bytes = Vec::new();
        for item in answer.items {
            bytes.extend(self.encode(LinkMessage::PageItem(item)));
        }
        bytes.extend(self.encode(LinkMessage::PageEnd(answer.end)));
        if self.controls.whole_page_writes {
            // The wrong build: the whole page goes in one write.
            self.direct_writes.insert(stream_id, bytes);
        } else {
            self.offers.enqueue(stream_id, bytes);
        }
        self.finish_after_drain.insert(stream_id);
    }

    fn follow_request(
        &mut self,
        stream_id: u64,
        request: FollowRequest,
        transport: &mut dyn LinkTransport,
        source: &mut dyn ScriptedSource,
    ) {
        if self.version_refused {
            self.streams.insert(stream_id, DaemonStream::Refused);
            return;
        }
        self.apply_focus(&request.focus, transport);
        let on_screen = self
            .offers
            .applied()
            .is_some_and(|focus| focus.session == request.session);
        transport.set_urgency(
            stream_id,
            agentstudio_link_wire::OfferClass::for_stream(StreamKind::LiveFollow, on_screen)
                .quiche_urgency(),
        );
        if self
            .offers
            .open_lane(
                stream_id,
                StreamKind::LiveFollow,
                Some(request.session.clone()),
            )
            .is_err()
        {
            return;
        }
        let crate::daemon_source::WorkspaceBinding::Ready(workspace) =
            source.follow_binding(&request.session)
        else {
            self.end_refused_follow(stream_id, &agentstudio_link_wire::PageEnd::Cancelled);
            return;
        };
        if let Err(refusal) = self.admit_read(stream_id, workspace) {
            // A follow refused at admission ends at once.
            self.end_refused_follow(stream_id, &refusal);
            return;
        }
        let after = match request.start {
            FollowStart::Fresh => EventNumber(0),
            FollowStart::After { position } => position,
        };
        // One follow per connection: a newer one, for this session or any
        // other, replaces the older, whose lane stops now (one live, one
        // closing; the gateway shuts its end too).
        // The cancel names the old stream, so it can only stop the old
        // upstream follow, even when the new one follows the same session.
        for (old_session, (old_stream, _)) in std::mem::take(&mut self.follow_lanes) {
            self.offers.stop(old_stream);
            self.cancel_upstream_follow(old_session, old_stream);
        }
        self.follow_lanes
            .insert(request.session.clone(), (stream_id, 0));
        self.streams.insert(stream_id, DaemonStream::ServingFollow);
        self.stats.follows_opened += 1;
        let follow = FollowKey {
            link: self.serial,
            stream_id,
            session: request.session.clone(),
        };
        for event in source.follow_in_workspace(
            &follow,
            after,
            self.admitting_ticket(),
            self.admitted_workspace(stream_id),
        ) {
            self.live(&request.session, event);
        }
    }

    fn live(&mut self, session: &SessionRef, event: SourceEvent) {
        self.stats.live_events_taken += 1;
        self.write_live(session, |frame_count| {
            LinkMessage::FollowEvent(FollowEvent {
                event: event.event,
                frame_count,
                frame: event.frame,
            })
        });
    }

    /// Writes one live frame (a saved event or an unsaved piece) on the
    /// session's follow lane with the lane's next frame count, unless its
    /// read was cut; a lane its reader stopped reading is cut off (R14).
    fn write_live(&mut self, session: &SessionRef, message: impl FnOnce(u64) -> LinkMessage) {
        let Some(stream_id) = self
            .follow_lanes
            .get(session)
            .map(|(stream_id, _)| *stream_id)
        else {
            return;
        };
        if !self.may_release(stream_id) {
            // Cut at release: the next turn's sweep ends the follow.
            return;
        }
        let Some((_, frame_count)) = self.follow_lanes.get_mut(session) else {
            return;
        };
        *frame_count += 1;
        let frame_count = *frame_count;
        let bytes = self.encode(message(frame_count));
        self.offers.enqueue(stream_id, bytes);
        if self.offers.pending_bytes(stream_id).unwrap_or(0) > LIVE_LANE_BOUND_BYTES {
            // The reader stopped reading: cut the follow off rather than
            // grow (R14); it ends as the session stream says, "continue".
            self.offers.discard_pending(stream_id);
            self.stats.follows_cut_off += 1;
            let end = self.encode(LinkMessage::FollowEnd(FollowEnd::Continue));
            self.offers.enqueue(stream_id, end);
            self.follow_lanes.remove(session);
            self.cancel_upstream_follow(session.clone(), stream_id);
            self.finish_after_drain.insert(stream_id);
        }
    }
}

#[path = "daemon_link_io.rs"]
mod daemon_link_io;

#[path = "daemon_link_focus.rs"]
mod daemon_link_focus;

#[path = "daemon_ticket_gate.rs"]
mod daemon_ticket_gate;

#[path = "daemon_source_hooks.rs"]
mod daemon_source_hooks;

#[path = "daemon_command_streams.rs"]
mod daemon_command_streams;
