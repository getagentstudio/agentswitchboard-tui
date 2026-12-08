//! The daemon side of the link (M9 with M8): it accepts the gateway's
//! streams, refuses a wire version it does not serve before any read, refuses
//! every command stream (M3), and lets the offer machine be the only code
//! that chooses what to write.
//!
//! A scripted source stands in for the Router: it answers pages, gives a
//! follow's backlog and counts every read it starts and every read cancelled.

use std::collections::{BTreeMap, BTreeSet};

use agentstudio_link_core::OfferMachine;
use agentstudio_link_wire::{
    ApplicationTag, CURRENT_WIRE_VERSION, ConnectionNumber, ControlRefusal, EventNumber, FollowEnd,
    FollowEvent, FollowRequest, FollowStart, LinkFrame, LinkFrameDecoder, LinkMessage, PageEnd,
    PageRequest, RequestId, RouterFrame, SessionRef, StreamHeader, StreamKind, StreamRefusal,
    WireVersion, encode_link_frame,
};

use crate::controls::NegativeControls;
use crate::transport::{LinkTransport, TransportError};

/// The scripted stand-in for the Router behind the daemon.
pub trait ScriptedSource: Send + 'static {
    /// Starts (and here completes) one Router read for a page-kind request.
    fn read_page(&mut self, request: &PageRequest) -> SourcePage;
    /// The read behind a stopped stream is cancelled.
    fn cancel_read(&mut self, request: RequestId);
    /// The events after `after` a follow starts with.
    fn follow_from(&mut self, session: &SessionRef, after: EventNumber) -> Vec<SourceEvent>;
}

/// One page as the source answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePage {
    pub items: Vec<RouterFrame>,
    pub end: PageEnd,
    /// The scripted source writes nothing for this page itself; the harness
    /// supplies the stream's bytes with `DaemonCommand::RawPageBytes` (V8's
    /// exact-size and framing cases).
    pub raw_bytes_follow: bool,
}

impl SourcePage {
    pub fn whole(items: Vec<RouterFrame>, as_of: u64) -> Self {
        let item_count = u32::try_from(items.len()).unwrap_or(u32::MAX);
        Self {
            items,
            end: PageEnd::Whole { as_of, item_count },
            raw_bytes_follow: false,
        }
    }

    pub fn ending(end: PageEnd) -> Self {
        Self {
            items: Vec::new(),
            end,
            raw_bytes_follow: false,
        }
    }
}

/// One live event as the source writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEvent {
    pub event: EventNumber,
    pub frame: RouterFrame,
}

/// What the harness tells the daemon while it runs.
#[derive(Clone, Debug)]
pub enum DaemonCommand {
    /// A live event for a followed session.
    Live {
        session: SessionRef,
        event: SourceEvent,
    },
    /// The session stream ends the follow (continue, start again, stop).
    EndFollow { session: SessionRef, end: FollowEnd },
    /// Write a raw frame body on a page stream (V8 exact-size and framing
    /// cases); the stream is finished only if `fin`.
    RawPageBytes {
        request: RequestId,
        bytes: Vec<u8>,
        fin: bool,
    },
    /// As `RawPageBytes`, acted on only by the side serving `connection`
    /// (V13: one connection's late completion, written after another
    /// connection's answer was shown).
    RawPageBytesOnConnection {
        connection: ConnectionNumber,
        request: RequestId,
        bytes: Vec<u8>,
        fin: bool,
    },
    /// Abandon a page stream's write half (a reset, so no clean finish).
    ResetPage { request: RequestId },
    /// The session stream loses one piece before the link: the next live
    /// event's frame count does not continue from the last (V6's live piece
    /// that does not continue from the text held).
    SkipLiveFrame { session: SessionRef },
    /// A live event that names an older connection, delivered on this one's
    /// follow stream (V6: data from the old connection arriving after the
    /// new one is in use). Its frame count is the lane's next, so only the
    /// connection it names tells it apart.
    LateLiveFromConnection {
        session: SessionRef,
        connection: ConnectionNumber,
        event: SourceEvent,
    },
    /// Ends the session's follow with an ending frame that names
    /// `connection`, then finishes the stream. Naming an older connection
    /// leaves the stream with no ending the gateway can accept (V6).
    FollowEndNamingConnection {
        session: SessionRef,
        connection: ConnectionNumber,
        end: FollowEnd,
    },
}

/// Counters a check can read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DaemonStats {
    pub tracked_bytes: usize,
    pub peak_tracked_bytes: usize,
    pub refused_versions: u64,
    pub refused_commands: u64,
    pub stale_frames_dropped: u64,
    pub follows_cut_off: u64,
    pub follows_opened: u64,
    /// Every history write's size, to check pieces stay at 16 KiB or less.
    pub largest_history_write: usize,
    /// Every history write since the last applied switch, in order.
    pub offered_order: Vec<HistoryWrite>,
    /// The switch number the offers follow now, once any was applied.
    pub applied_switch: Option<u64>,
    /// History bytes offered to the transport, in all, counted when the
    /// offer machine chose the write (before the transport took any of it).
    pub history_bytes_offered: u64,
    /// Page bytes the transport accepted, per request: counted only after
    /// `stream_send` returned them as written, so it grows only while that
    /// page's stream and the connection have credit.
    pub history_bytes_accepted: BTreeMap<RequestId, u64>,
    /// Page streams whose last byte and clean finish the transport
    /// accepted, in order, with the connection each was on.
    pub page_finishes: Vec<PageFinish>,
}

/// A page stream the daemon finished: the transport accepted its last byte
/// and its clean finish on this connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageFinish {
    pub connection: Option<ConnectionNumber>,
    pub request: RequestId,
}

/// One history write as the daemon made it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryWrite {
    pub stream_id: u64,
    /// The write belonged to the session on the screen when it was made.
    pub on_screen: bool,
    pub bytes: usize,
}

#[derive(Debug)]
enum DaemonStream {
    Opening(LinkFrameDecoder),
    Control(LinkFrameDecoder),
    AwaitingPageRequest(LinkFrameDecoder),
    AwaitingFollowRequest(LinkFrameDecoder),
    ServingPage(RequestId),
    ServingFollow,
    Refused,
}

/// Bytes a live lane may hold for a reader that stopped reading before the
/// follow is cut off (R14: the sender's memory stays within its limit).
pub const LIVE_LANE_BOUND_BYTES: usize = 1024 * 1024;

const READ_CHUNK: usize = 16 * 1024;
/// Per-request records the daemon keeps for checks (accepted page bytes,
/// page finishes): the most recent this many.
pub(crate) const PAGE_RECORDS_KEPT: usize = 1024;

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
}

impl DaemonLink {
    pub fn new(controls: NegativeControls) -> Self {
        Self {
            controls: controls.effective(),
            served_version: CURRENT_WIRE_VERSION,
            connection: None,
            version_refused: false,
            offers: OfferMachine::new(),
            streams: BTreeMap::new(),
            finish_after_drain: BTreeSet::new(),
            follow_lanes: BTreeMap::new(),
            page_sessions: BTreeMap::new(),
            direct_writes: BTreeMap::new(),
            stats: DaemonStats::default(),
            read_buffer: vec![0; READ_CHUNK],
        }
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
                | DaemonStream::AwaitingFollowRequest(decoder) => decoder.tracked_bytes(),
                _ => 0,
            })
            .sum();
        let direct: usize = self.direct_writes.values().map(Vec::len).sum();
        let tracked = self.offers.tracked_bytes() + decoders + direct;
        self.stats.tracked_bytes = tracked;
        self.stats.peak_tracked_bytes = self.stats.peak_tracked_bytes.max(tracked);
    }

    /// Reads every readable stream: requests are small and always read.
    pub fn read(&mut self, transport: &mut dyn LinkTransport, source: &mut dyn ScriptedSource) {
        for stream_id in transport.readable() {
            while let Ok((len, fin)) = transport.stream_recv(stream_id, &mut self.read_buffer) {
                let bytes = self.read_buffer[..len].to_vec();
                self.stream_bytes(stream_id, &bytes, transport, source);
                if fin || len == 0 {
                    break;
                }
            }
        }
        self.update_tracked();
    }

    fn stream_bytes(
        &mut self,
        stream_id: u64,
        bytes: &[u8],
        transport: &mut dyn LinkTransport,
        source: &mut dyn ScriptedSource,
    ) {
        let stream = self
            .streams
            .entry(stream_id)
            .or_insert_with(|| DaemonStream::Opening(LinkFrameDecoder::new()));
        let frames = match stream {
            DaemonStream::Opening(decoder)
            | DaemonStream::Control(decoder)
            | DaemonStream::AwaitingPageRequest(decoder)
            | DaemonStream::AwaitingFollowRequest(decoder) => match decoder.feed(bytes) {
                Ok(frames) => frames,
                Err(_) => {
                    transport.shutdown_read(stream_id);
                    self.streams.insert(stream_id, DaemonStream::Refused);
                    return;
                }
            },
            _ => return,
        };
        for frame in frames {
            self.frame(stream_id, frame, transport, source);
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
            }
            (DaemonStream::Control(decoder), LinkMessage::Switch(focus)) => {
                self.streams
                    .insert(stream_id, DaemonStream::Control(decoder));
                self.apply_focus(&focus);
            }
            (DaemonStream::AwaitingPageRequest(_), LinkMessage::PageRequest(request)) => {
                self.page_request(stream_id, request, transport, source);
            }
            (DaemonStream::AwaitingFollowRequest(_), LinkMessage::FollowRequest(request)) => {
                self.follow_request(stream_id, request, transport, source);
            }
            (state, _) => {
                self.streams.insert(stream_id, state);
            }
        }
    }

    fn apply_focus(&mut self, focus: &agentstudio_link_wire::ScreenFocus) {
        if self.offers.apply_focus(focus) {
            self.stats.offered_order.clear();
        }
        self.stats.applied_switch = self.offers.applied().map(|applied| applied.switch_number.0);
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
                // M3 accepts no command: refused, counted, nothing changes.
                let _ = self.offers.open_lane(stream_id, StreamKind::Command, None);
                self.stats.refused_commands = self.offers.refused_commands();
                self.refuse_stream(
                    stream_id,
                    StreamRefusal::CommandStreamReservedInM3,
                    transport,
                );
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
        let reply = if version == self.served_version {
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
        self.apply_focus(&request.focus);
        let on_screen = self
            .offers
            .applied()
            .is_some_and(|focus| focus.session == request.session);
        transport.set_urgency(
            stream_id,
            agentstudio_link_wire::OfferClass::for_stream(StreamKind::Page, on_screen)
                .quiche_urgency(),
        );
        let answer = source.read_page(&request);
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
            return;
        }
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
        self.apply_focus(&request.focus);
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
        let after = match request.start {
            FollowStart::Fresh => EventNumber(0),
            FollowStart::After { position } => position,
        };
        // One follow per connection: a newer one, for this session or any
        // other, replaces the older, whose lane stops now (one live, one
        // closing; the gateway shuts its end too).
        for (_, (old_stream, _)) in std::mem::take(&mut self.follow_lanes) {
            self.offers.stop(old_stream);
        }
        self.follow_lanes
            .insert(request.session.clone(), (stream_id, 0));
        self.streams.insert(stream_id, DaemonStream::ServingFollow);
        self.stats.follows_opened += 1;
        for event in source.follow_from(&request.session, after) {
            self.live(&request.session, event);
        }
    }

    fn live(&mut self, session: &SessionRef, event: SourceEvent) {
        let Some((stream_id, frame_count)) = self.follow_lanes.get_mut(session) else {
            return;
        };
        *frame_count += 1;
        let (stream_id, frame_count) = (*stream_id, *frame_count);
        let bytes = self.encode(LinkMessage::FollowEvent(FollowEvent {
            event: event.event,
            frame_count,
            frame: event.frame,
        }));
        self.offers.enqueue(stream_id, bytes);
        if self.offers.pending_bytes(stream_id).unwrap_or(0) > LIVE_LANE_BOUND_BYTES {
            // The reader stopped reading: cut the follow off rather than
            // grow (R14); it ends as the session stream says, "continue".
            self.offers.discard_pending(stream_id);
            self.stats.follows_cut_off += 1;
            let end = self.encode(LinkMessage::FollowEnd(FollowEnd::Continue));
            self.offers.enqueue(stream_id, end);
            self.follow_lanes.remove(session);
            self.finish_after_drain.insert(stream_id);
        }
    }

    /// One turn: commands, stopped streams, the offer machine's choice, and
    /// finishes for drained lanes.
    pub fn turn(
        &mut self,
        transport: &mut dyn LinkTransport,
        source: &mut dyn ScriptedSource,
        commands: Vec<DaemonCommand>,
    ) {
        for command in commands {
            self.command(command, transport);
        }
        self.write_direct(transport);
        let lanes: Vec<u64> = self.streams.keys().copied().collect();
        let mut writable = BTreeSet::new();
        for stream_id in lanes {
            if !self.offers.has_lane(stream_id) {
                continue;
            }
            match transport.stream_capacity(stream_id) {
                Err(TransportError::Stopped) => self.offers.stop(stream_id),
                Ok(room) if room > 0 => {
                    writable.insert(stream_id);
                }
                _ => {}
            }
        }
        let plan = self.offers.turn(|stream_id| writable.contains(&stream_id));
        for stream_id in plan.cancelled_reads {
            if let Some(DaemonStream::ServingPage(request)) = self.streams.get(&stream_id) {
                source.cancel_read(*request);
            }
            // A stopped follow lane takes no more live events.
            self.follow_lanes
                .retain(|_, (lane_stream, _)| *lane_stream != stream_id);
            transport.reset_write(stream_id);
            self.finish_after_drain.remove(&stream_id);
            self.direct_writes.remove(&stream_id);
            self.streams.insert(stream_id, DaemonStream::Refused);
        }
        for write in plan.writes {
            if write.history {
                self.stats.history_bytes_offered += write.bytes.len() as u64;
                self.stats.largest_history_write =
                    self.stats.largest_history_write.max(write.bytes.len());
                self.stats.offered_order.push(HistoryWrite {
                    stream_id: write.stream_id,
                    on_screen: write.class == agentstudio_link_wire::OfferClass::OnScreen,
                    bytes: write.bytes.len(),
                });
            }
            let sent = transport.stream_send(write.stream_id, &write.bytes, false);
            if write.history
                && let Ok(accepted) = sent
            {
                self.history_accepted(write.stream_id, accepted);
            }
            match sent {
                Ok(sent) if sent < write.bytes.len() => {
                    self.offers
                        .requeue_front(write.stream_id, write.bytes[sent..].to_vec());
                }
                Ok(_) => {}
                Err(TransportError::Done) => {
                    self.offers.requeue_front(write.stream_id, write.bytes);
                }
                Err(_) => self.offers.stop(write.stream_id),
            }
        }
        self.finish_drained(transport);
        self.update_tracked();
    }

    fn command(&mut self, command: DaemonCommand, transport: &mut dyn LinkTransport) {
        match command {
            DaemonCommand::Live { session, event } => self.live(&session, event),
            DaemonCommand::EndFollow { session, end } => {
                if let Some((stream_id, _)) = self.follow_lanes.remove(&session) {
                    let bytes = self.encode(LinkMessage::FollowEnd(end));
                    self.offers.enqueue(stream_id, bytes);
                    self.finish_after_drain.insert(stream_id);
                }
            }
            DaemonCommand::RawPageBytes {
                request,
                bytes,
                fin,
            } => self.raw_page_bytes(request, bytes, fin),
            DaemonCommand::RawPageBytesOnConnection {
                connection,
                request,
                bytes,
                fin,
            } => {
                if self.connection == Some(connection) {
                    self.raw_page_bytes(request, bytes, fin);
                }
            }
            DaemonCommand::ResetPage { request } => {
                let stream_id = self.serving_stream(request);
                if let Some(stream_id) = stream_id {
                    self.finish_after_drain.remove(&stream_id);
                    self.offers.discard_pending(stream_id);
                    self.offers.close_lane(stream_id);
                    transport.reset_write(stream_id);
                    self.streams.insert(stream_id, DaemonStream::Refused);
                }
            }
            DaemonCommand::SkipLiveFrame { session } => {
                if let Some((_, frame_count)) = self.follow_lanes.get_mut(&session) {
                    *frame_count += 1;
                }
            }
            DaemonCommand::LateLiveFromConnection {
                session,
                connection,
                event,
            } => {
                let Some((stream_id, frame_count)) = self.follow_lanes.get(&session).copied()
                else {
                    return;
                };
                let frame = LinkFrame {
                    version: self.served_version,
                    connection,
                    message: LinkMessage::FollowEvent(FollowEvent {
                        event: event.event,
                        frame_count: frame_count + 1,
                        frame: event.frame,
                    }),
                };
                if let Ok(bytes) = encode_link_frame(&frame) {
                    self.offers.enqueue(stream_id, bytes);
                }
            }
            DaemonCommand::FollowEndNamingConnection {
                session,
                connection,
                end,
            } => {
                let Some((stream_id, _)) = self.follow_lanes.remove(&session) else {
                    return;
                };
                let frame = LinkFrame {
                    version: self.served_version,
                    connection,
                    message: LinkMessage::FollowEnd(end),
                };
                if let Ok(bytes) = encode_link_frame(&frame) {
                    self.offers.enqueue(stream_id, bytes);
                }
                self.finish_after_drain.insert(stream_id);
            }
        }
    }

    /// Writes raw bytes on the stream serving `request`, finishing it after
    /// them only if `fin`.
    fn raw_page_bytes(&mut self, request: RequestId, bytes: Vec<u8>, fin: bool) {
        if let Some(stream_id) = self.serving_stream(request) {
            self.finish_after_drain.remove(&stream_id);
            self.offers.discard_pending(stream_id);
            self.offers.enqueue(stream_id, bytes);
            if fin {
                self.finish_after_drain.insert(stream_id);
            }
        }
    }

    /// Counts page bytes the transport took from a write: only what
    /// `stream_send` returned as written, never a write it refused and the
    /// offer machine put back.
    fn history_accepted(&mut self, stream_id: u64, accepted: usize) {
        if accepted == 0 {
            return;
        }
        if let Some(DaemonStream::ServingPage(request)) = self.streams.get(&stream_id) {
            *self
                .stats
                .history_bytes_accepted
                .entry(*request)
                .or_insert(0) += accepted as u64;
            if self.stats.history_bytes_accepted.len() > PAGE_RECORDS_KEPT {
                self.stats.history_bytes_accepted.pop_first();
            }
        }
    }

    fn serving_stream(&self, request: RequestId) -> Option<u64> {
        self.streams.iter().find_map(|(stream_id, stream)| {
            matches!(stream, DaemonStream::ServingPage(serving) if *serving == request)
                .then_some(*stream_id)
        })
    }

    fn write_direct(&mut self, transport: &mut dyn LinkTransport) {
        let streams: Vec<u64> = self.direct_writes.keys().copied().collect();
        for stream_id in streams {
            let Some(bytes) = self.direct_writes.remove(&stream_id) else {
                continue;
            };
            let sent = transport.stream_send(stream_id, &bytes, false);
            if let Ok(written) = sent
                && written > 0
            {
                // The wrong build's single history writes, for V8's piece
                // and order oracle.
                self.history_accepted(stream_id, written);
                self.stats.largest_history_write = self.stats.largest_history_write.max(written);
                self.stats.history_bytes_offered += written as u64;
                let on_screen = self.offers.applied().is_some_and(|focus| {
                    self.page_sessions.get(&stream_id) == Some(&focus.session)
                });
                self.stats.offered_order.push(HistoryWrite {
                    stream_id,
                    on_screen,
                    bytes: written,
                });
            }
            match sent {
                Ok(sent) if sent < bytes.len() => {
                    self.direct_writes.insert(stream_id, bytes[sent..].to_vec());
                }
                Ok(_) => {}
                Err(TransportError::Done) => {
                    self.direct_writes.insert(stream_id, bytes);
                }
                Err(_) => {}
            }
        }
    }

    fn finish_drained(&mut self, transport: &mut dyn LinkTransport) {
        let drained: Vec<u64> = self
            .finish_after_drain
            .iter()
            .copied()
            .filter(|stream_id| {
                self.offers.pending_bytes(*stream_id).unwrap_or(0) == 0
                    && !self.direct_writes.contains_key(stream_id)
            })
            .collect();
        for stream_id in drained {
            if transport.stream_send(stream_id, &[], true).is_ok() {
                self.finish_after_drain.remove(&stream_id);
                self.offers.close_lane(stream_id);
                if let Some(DaemonStream::ServingPage(request)) = self.streams.get(&stream_id) {
                    self.stats.page_finishes.push(PageFinish {
                        connection: self.connection,
                        request: *request,
                    });
                    if self.stats.page_finishes.len() > PAGE_RECORDS_KEPT {
                        self.stats.page_finishes.remove(0);
                    }
                }
            }
        }
    }
}
