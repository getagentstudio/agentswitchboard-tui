//! The daemon link's traffic with its transport: reading what the gateway
//! sends, and each turn's commands, the offer machine's writes, and the
//! finishes of drained lanes. A child of `daemon_link`, so it works on the
//! link's own state.

use std::collections::BTreeSet;

use agentstudio_link_wire::{
    FollowEvent, LinkFrame, LinkFrameDecoder, LinkMessage, RequestId, encode_link_frame,
};

use super::{
    DaemonCommand, DaemonLink, DaemonStream, HistoryWrite, PAGE_RECORDS_KEPT, PageFinish,
    ScriptedSource,
};
use crate::link_transport::{LinkTransport, TransportError};

impl DaemonLink {
    /// Reads every readable stream: requests are small and always read.
    pub fn read(&mut self, transport: &mut dyn LinkTransport, source: &mut dyn ScriptedSource) {
        for stream_id in transport.readable() {
            while let Ok((len, fin)) = transport.stream_recv(stream_id, &mut self.read_buffer) {
                let bytes = self.read_buffer.get(..len).unwrap_or_default().to_vec();
                self.stream_bytes(stream_id, &bytes, transport, source);
                if fin || len == 0 {
                    break;
                }
            }
        }
        self.deliver_upstream_cancels(source);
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
            | DaemonStream::AwaitingFollowRequest(decoder)
            | DaemonStream::AwaitingCommand(decoder) => match decoder.feed(bytes) {
                Ok(frames) => frames,
                Err(error) => {
                    self.stats.frames_refused += 1;
                    self.stats.last_frame_refusal = Some(error);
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

    /// One turn: commands, stopped streams, the offer machine's choice, and
    /// finishes for drained lanes.
    pub fn turn(
        &mut self,
        transport: &mut dyn LinkTransport,
        source: &mut dyn ScriptedSource,
        commands: Vec<DaemonCommand>,
    ) {
        // The release barrier first: nothing an authority change cut is
        // written this turn or after (R40, R2).
        self.release_sweep(transport);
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
        // A data lane gives at most one write a turn, its front: that write
        // is the rest of a partly sent frame exactly when the lane was
        // mid-frame before the plan took it.
        let mid_frame: BTreeSet<u64> = writable
            .iter()
            .copied()
            .filter(|stream_id| self.offers.has_partial_frame(*stream_id))
            .collect();
        let plan = self.offers.turn(|stream_id| writable.contains(&stream_id));
        for stream_id in plan.cancelled_reads {
            self.cancel_upstream_read(stream_id);
            // A stopped follow lane takes no more live events, and its
            // upstream follow stops with it (R6).
            self.cancel_upstream_follow_on_stream(stream_id);
            self.follow_lanes
                .retain(|_, (lane_stream, _)| *lane_stream != stream_id);
            transport.reset_write(stream_id);
            self.finish_after_drain.remove(&stream_id);
            self.direct_writes.remove(&stream_id);
            self.streams.insert(stream_id, DaemonStream::Refused);
            // A cancelled read releases nothing more: its fence goes with it.
            self.forget_read_fence(stream_id);
        }
        let mut cut_at_hand_over = BTreeSet::new();
        for write in plan.writes {
            if cut_at_hand_over.contains(&write.stream_id) {
                continue;
            }
            // The release barrier again, at the hand-over itself: an
            // authority change committed since the sweep cuts the read
            // before any of this write leaves.
            let Some(sent) = self.send_if_released(
                write.stream_id,
                &write.bytes,
                false,
                mid_frame.contains(&write.stream_id),
                transport,
            ) else {
                cut_at_hand_over.insert(write.stream_id);
                continue;
            };
            if write.history {
                self.stats.history_bytes_offered += write.bytes.len() as u64;
                self.stats.largest_history_write =
                    self.stats.largest_history_write.max(write.bytes.len());
                self.record_history_write(HistoryWrite {
                    stream_id: write.stream_id,
                    request: self.page_request_on(write.stream_id),
                    on_screen: write.class == agentstudio_link_wire::OfferClass::OnScreen,
                    bytes: write.bytes.len(),
                });
            }
            if write.history
                && let Ok(accepted) = sent
            {
                self.history_accepted(write.stream_id, accepted);
            }
            if let Ok(accepted) = sent
                && matches!(
                    self.streams.get(&write.stream_id),
                    Some(DaemonStream::ServingFollow)
                )
            {
                self.stats.live_bytes_accepted += accepted as u64;
            }
            match sent {
                Ok(sent) if sent < write.bytes.len() => {
                    self.offers.requeue_front(
                        write.stream_id,
                        write.bytes.get(sent..).unwrap_or_default().to_vec(),
                    );
                }
                Ok(_) => {}
                Err(TransportError::Done) => {
                    self.offers.requeue_front(write.stream_id, write.bytes);
                }
                Err(_) => self.offers.stop(write.stream_id),
            }
        }
        self.finish_drained(transport);
        self.retire_done_streams(transport);
        self.deliver_upstream_cancels(source);
        self.update_tracked();
    }

    /// Lets go of every page, refused or ended follow stream the daemon is
    /// done with: nothing of it is left to write (its lane is closed, by a
    /// clean finish or a stop, and nothing waits to finish or be written
    /// directly) and the transport says nothing more can arrive on it. Its
    /// session goes with it. What a connection keeps then stays near what is
    /// open at once, however many pages it serves (R14).
    fn retire_done_streams(&mut self, transport: &dyn LinkTransport) {
        let done: Vec<u64> = self
            .streams
            .iter()
            .filter(|(stream_id, stream)| {
                matches!(
                    stream,
                    DaemonStream::ServingPage(_)
                        | DaemonStream::ServingFollow
                        | DaemonStream::ServingCommand(_)
                        | DaemonStream::Refused
                ) && !self.offers.has_lane(**stream_id)
                    && !self.awaiting_command.contains(stream_id)
                    && !self.finish_after_drain.contains(stream_id)
                    && !self.direct_writes.contains_key(stream_id)
                    && !self
                        .follow_lanes
                        .values()
                        .any(|(lane_stream, _)| lane_stream == *stream_id)
                    && transport.stream_gone(**stream_id)
            })
            .map(|(stream_id, _)| *stream_id)
            .collect();
        for stream_id in done {
            self.streams.remove(&stream_id);
            self.page_sessions.remove(&stream_id);
            self.forget_read_fence(stream_id);
        }
    }

    fn command(&mut self, command: DaemonCommand, transport: &mut dyn LinkTransport) {
        match command {
            DaemonCommand::AnswerCommand { command, outcome } => {
                self.answer_command(command, outcome);
            }
            DaemonCommand::AnswerPage { read, page } => self.answer_page(read, page),
            DaemonCommand::LiveOn { follow, event } => self.live_on(&follow, event),
            DaemonCommand::PieceOn { follow, frame } => self.piece_on(&follow, frame),
            DaemonCommand::BindingRevokedOn { follow } => {
                self.end_follow_on(&follow, agentstudio_link_wire::FollowEnd::NotAdmitted)
            }
            DaemonCommand::EndFollowOn { follow, end } => {
                self.end_follow_on(&follow, self.follow_ending(follow.stream_id, end))
            }
            DaemonCommand::Live { session, event } => self.live(&session, event),
            DaemonCommand::EndFollow { session, end } => {
                if let Some((stream_id, _)) = self.follow_lanes.remove(&session) {
                    let end = self.follow_ending(stream_id, end);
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
            // No bytes is no write: only the finish, if asked.
            if !bytes.is_empty() {
                self.offers.enqueue(stream_id, bytes);
            }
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

    pub(super) fn serving_stream(&self, request: RequestId) -> Option<u64> {
        self.streams.iter().find_map(|(stream_id, stream)| {
            matches!(stream, DaemonStream::ServingPage(serving) if *serving == request)
                .then_some(*stream_id)
        })
    }

    /// The page request a stream serves, if it serves one.
    fn page_request_on(&self, stream_id: u64) -> Option<RequestId> {
        match self.streams.get(&stream_id) {
            Some(DaemonStream::ServingPage(request)) => Some(*request),
            _ => None,
        }
    }

    fn write_direct(&mut self, transport: &mut dyn LinkTransport) {
        let streams: Vec<u64> = self.direct_writes.keys().copied().collect();
        for stream_id in streams {
            let Some(bytes) = self.direct_writes.remove(&stream_id) else {
                continue;
            };
            // Direct writes are page bytes: a cut page is reset either way.
            let Some(sent) = self.send_if_released(stream_id, &bytes, false, true, transport)
            else {
                continue;
            };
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
                self.record_history_write(HistoryWrite {
                    stream_id,
                    request: self.page_request_on(stream_id),
                    on_screen,
                    bytes: written,
                });
            }
            match sent {
                Ok(sent) if sent < bytes.len() => {
                    self.direct_writes
                        .insert(stream_id, bytes.get(sent..).unwrap_or_default().to_vec());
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
            // The finish is what lets the gateway publish a page, so it
            // passes the release barrier at its hand-over like any write; a
            // read cut there is reset, never finished.
            let Some(sent) = self.send_if_released(stream_id, &[], true, true, transport) else {
                continue;
            };
            if sent.is_ok() {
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
