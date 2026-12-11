//! The gateway link's traffic with its transport: reading each stream the
//! current connection delivers (the fence drops what an old one sends,
//! R33), and each turn's writes: page asks and follows started, shutdowns,
//! released streams and queued frames flushed. A child of `gateway_link`, so
//! it works on the link's own state.

use agentstudio_link_core::{FollowEffect, StreamRef};
use agentstudio_link_wire::wire_limits::MAX_LINK_BODY_BYTES;
use agentstudio_link_wire::{
    ApplicationTag, ConnectionNumber, FollowRequest, FollowStart, LinkFrame, LinkFrameDecoder,
    LinkMessage, OfferClass, PageStreamReader, SessionRef, StreamHeader, StreamKind,
};

use super::{CONTROL_READ_OUTPUT_BYTES, Decoded, GatewayLink, GatewayStream, LocalWakePageRead};
use crate::link_transport::{BIDI_STREAM_STEP, LinkTransport, TransportError};
use crate::shim_messages::{GatewayCommand, GatewayOutput};

impl GatewayLink {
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
        // After the packet's own frames: an ending it carries starts the next
        // attempt first, and that attempt is not heard by the same packet.
        if packet_arrived && self.connection.current() == Some(number) {
            self.far_end_heard(number);
        }
        self.update_tracked();
    }

    /// A packet from the far end arrived on `number`. When the follow's
    /// current attempt was asked for on this connection and its ask has left
    /// for the transport, the far end is alive after the ask, so the attempt
    /// is open even before its first frame: a follow after a page carries
    /// nothing while its session is quiet, and an idle watch is never taken
    /// for a silent link. An attempt not asked for yet (its open deferred) or
    /// whose ask still waits in the outbound queue is not heard.
    fn far_end_heard(&mut self, number: ConnectionNumber) {
        let Some(follow) = self.follow.as_mut() else {
            return;
        };
        if follow.pending_open.is_some() {
            return;
        }
        let Some((stream_number, stream_id)) = follow.stream else {
            return;
        };
        let ask_still_queued = self
            .connections
            .get(&number)
            .is_some_and(|streams| streams.outbound.contains_key(&stream_id));
        if stream_number == number && !ask_still_queued {
            follow.machine.on_attempt_heard();
        }
    }

    /// The fence: nothing from an old connection is shown (R33).
    pub(super) fn drop_stale(&mut self, transport: &mut dyn LinkTransport) {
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
            let bytes = self.read_buffer.get(..len).unwrap_or_default().to_vec();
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
                let had_ending = reader.has_ending();
                let verdict = reader.on_bytes(bytes);
                if !had_ending && reader.has_ending() {
                    self.stats.page_endings_read += 1;
                }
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
            LinkMessage::FollowPiece(piece) => {
                // Unsaved live text, in the follow's own frame order (R7).
                let effect = follow.machine.on_piece(piece.frame_count);
                if effect == FollowEffect::HandOnPiece {
                    self.emit(GatewayOutput::LivePiece { frame: piece.frame });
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

    pub(super) fn start_pages(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) {
        // No new page is asked of the daemon while the screen is still owed
        // an output: the link takes in nothing new until it has caught up.
        if !self.reads_admitted(number) || !self.owed_outputs.is_empty() {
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
    pub(super) fn retire_follow_stream(&mut self, stream: Option<(ConnectionNumber, u64)>) {
        if let Some((number, stream_id)) = stream
            && let Some(streams) = self.connections.get_mut(&number)
        {
            streams.streams.remove(&stream_id);
            streams.shutdowns.push(stream_id);
        }
    }

    pub(super) fn open_follow(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) {
        if !self.reads_admitted(number) || transport.peer_streams_left() == 0 {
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
    pub(super) fn apply_shutdowns(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) {
        let Some(streams) = self.connections.get_mut(&number) else {
            return;
        };
        for stream_id in std::mem::take(&mut streams.shutdowns) {
            transport.shutdown_read(stream_id);
            streams.outbound.remove(&stream_id);
        }
    }

    pub(super) fn release_gone_streams(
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

    pub(super) fn flush(&mut self, number: ConnectionNumber, transport: &mut dyn LinkTransport) {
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
}
