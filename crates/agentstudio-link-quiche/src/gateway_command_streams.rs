//! The gateway link's command streams (M4, gw/DEL-05): each command call or
//! stage piece goes up on its own command stream, opened only on the
//! connection it names and only once that connection admits reads, as a page
//! is. At most `UPWARD_STREAM_SLOTS` are open at once; the rest wait, the
//! most urgent first, and each stream's QUIC urgency follows its call's rank,
//! so a stop or a status question is never behind a prompt or a piece (R49).
//!
//! A send is made at most once. A send naming another connection is never
//! made; a lost connection takes its open and waiting sends with it, and
//! nothing is sent again on the next one (R42): the shim learns of the loss
//! and asks what happened. Each call ends in its reply, or in a failure that
//! says whether it ever left. A child of `gateway_link`, so it works on the
//! link's own state.

use agentstudio_link_wire::wire_limits::UPWARD_STREAM_SLOTS;
use agentstudio_link_wire::{
    ApplicationTag, CommandCall, CommandKind, CommandPiece, CommandPriority, CommandWireOutcome,
    ConnectionNumber, FramingError, LinkFrame, LinkFrameDecoder, LinkMessage, RequestId,
    StreamHeader, StreamKind,
};

use super::{GatewayLink, GatewayStream};
use crate::link_transport::LinkTransport;
use crate::shim_messages::{CommandStreamFailure, GatewayOutput};

/// The most command sends one connection holds, open and waiting: twice
/// the upward slots, so a shim that keeps within the slots never meets it.
pub const COMMAND_SENDS_HELD_MAX: usize = 2 * UPWARD_STREAM_SLOTS;

/// One upward command message waiting for its stream.
#[derive(Debug)]
pub(super) enum UpwardSend {
    Call(CommandCall),
    Piece(CommandPiece),
}

impl UpwardSend {
    fn request(&self) -> RequestId {
        match self {
            Self::Call(call) => call.request_id,
            Self::Piece(piece) => piece.request_id,
        }
    }

    /// Its upward rank (R49).
    fn priority(&self) -> CommandPriority {
        match self {
            Self::Call(call) => CommandKind::from(call.kind).priority(),
            Self::Piece(_) => CommandKind::StagePiece.priority(),
        }
    }

    fn message(self) -> LinkMessage {
        match self {
            Self::Call(call) => LinkMessage::CommandCall(call),
            Self::Piece(piece) => LinkMessage::CommandPiece(piece),
        }
    }
}

/// The QUIC urgency of a command stream of `priority` (0 is most urgent):
/// rank 1 with control, then ordinary commands, then prompt pieces, all
/// ahead of the session on the screen (urgency 3).
pub fn command_stream_urgency(priority: CommandPriority) -> u8 {
    match priority {
        CommandPriority::Urgent => 0,
        CommandPriority::Normal => 1,
        CommandPriority::UploadPiece => 2,
    }
}

/// What one owed output holds while the link keeps it: its own size, plus
/// the Router's bytes a command reply carries.
pub(super) fn owed_output_bytes(output: &GatewayOutput) -> usize {
    let carried = match output {
        GatewayOutput::CommandReply { reply, .. } => match &reply.outcome {
            CommandWireOutcome::Answered(router) => router.len(),
            CommandWireOutcome::Refused(_) | CommandWireOutcome::Unavailable => 0,
        },
        _ => 0,
    };
    std::mem::size_of::<GatewayOutput>() + carried
}

impl GatewayLink {
    /// Command streams holding a slot on `number` now: open ones, and
    /// retired ones not yet gone.
    fn open_command_streams_on(&self, number: ConnectionNumber) -> usize {
        self.connections.get(&number).map_or(0, |streams| {
            streams
                .streams
                .values()
                .filter(|stream| {
                    matches!(
                        stream,
                        GatewayStream::Command { .. } | GatewayStream::RetiredCommand
                    )
                })
                .count()
        })
    }

    fn command_failed(
        &mut self,
        connection: ConnectionNumber,
        request: RequestId,
        failure: CommandStreamFailure,
    ) {
        self.emit(GatewayOutput::CommandStreamFailed {
            connection,
            request,
            failure,
        });
    }

    /// Takes a send for `connection` on the current connection `number`:
    /// it waits for a slot, or is never sent.
    pub(super) fn hold_command_send(
        &mut self,
        number: ConnectionNumber,
        connection: ConnectionNumber,
        send: UpwardSend,
    ) {
        let request = send.request();
        if connection != number
            || !self.reads_admitted(number)
            || (self.version.0 == 1
                && matches!(&send,UpwardSend::Call(call) if call.kind==agentstudio_link_wire::CommandCallKind::SettingsChange))
        {
            self.command_failed(connection, request, CommandStreamFailure::NotSent);
            return;
        }
        let open = self.open_command_streams_on(number);
        let Some(streams) = self.connections.get_mut(&number) else {
            self.command_failed(connection, request, CommandStreamFailure::NotSent);
            return;
        };
        if open + streams.waiting_commands.len() >= COMMAND_SENDS_HELD_MAX {
            self.command_failed(connection, request, CommandStreamFailure::NotSent);
            return;
        }
        streams.waiting_commands.push_back(send);
    }

    /// The shim waits no longer for `request` on `connection`: a waiting
    /// send is dropped unsent, and an open stream is shut for reading, so
    /// the daemon lets go of its lane and nothing of it is handed on. Its
    /// slot is free once the stream is gone, when the daemon's lane is too.
    /// A lost connection's calls are already gone.
    pub(super) fn retire_command_call(
        &mut self,
        number: ConnectionNumber,
        connection: ConnectionNumber,
        request: RequestId,
    ) {
        if connection != number {
            return;
        }
        let Some(streams) = self.connections.get_mut(&number) else {
            return;
        };
        streams
            .waiting_commands
            .retain(|send| send.request() != request);
        let open = streams.streams.iter().find_map(|(stream_id, stream)| {
            matches!(stream, GatewayStream::Command { request: on, .. } if *on == request)
                .then_some(*stream_id)
        });
        if let Some(stream_id) = open {
            streams
                .streams
                .insert(stream_id, GatewayStream::RetiredCommand);
            streams.shutdowns.push(stream_id);
            self.stats.command_calls_retired += 1;
        }
    }

    /// Opens a command stream for each waiting send while a slot is free,
    /// the most urgent first and in arrival order within a rank.
    pub(super) fn open_command_streams(
        &mut self,
        number: ConnectionNumber,
        transport: &mut dyn LinkTransport,
    ) {
        if !self.reads_admitted(number) {
            return;
        }
        while self.open_command_streams_on(number) < UPWARD_STREAM_SLOTS
            && transport.peer_streams_left() > 0
        {
            let Some(streams) = self.connections.get_mut(&number) else {
                return;
            };
            let most_urgent = streams
                .waiting_commands
                .iter()
                .enumerate()
                .min_by_key(|(index, send)| (send.priority(), *index))
                .map(|(index, _)| index);
            let Some(send) = most_urgent.and_then(|index| streams.waiting_commands.remove(index))
            else {
                return;
            };
            let Some(stream_id) = self.allocate_stream(number) else {
                return;
            };
            transport.set_urgency(stream_id, command_stream_urgency(send.priority()));
            let request = send.request();
            if let Some(streams) = self.connections.get_mut(&number) {
                streams.streams.insert(
                    stream_id,
                    GatewayStream::Command {
                        request,
                        decoder: LinkFrameDecoder::new(),
                        answered: false,
                    },
                );
            }
            self.queue_frames(
                number,
                stream_id,
                &[
                    LinkMessage::StreamOpen(StreamHeader {
                        application: ApplicationTag::Sessions,
                        kind: StreamKind::Command,
                    }),
                    send.message(),
                ],
                true,
            );
        }
    }

    /// The frames a command stream decoded: its one reply, or the daemon's
    /// refusal of the stream, is handed on once; a frame that fails its
    /// check cuts the stream.
    pub(super) fn command_frames(
        &mut self,
        number: ConnectionNumber,
        stream_id: u64,
        decoded: Result<Vec<LinkFrame>, FramingError>,
    ) {
        let frames = match decoded {
            Ok(frames) => frames,
            Err(error) => {
                let removed = self.connections.get_mut(&number).and_then(|streams| {
                    streams.shutdowns.push(stream_id);
                    streams.streams.remove(&stream_id)
                });
                self.emit(GatewayOutput::FrameRefused(error));
                if let Some(GatewayStream::Command {
                    request, answered, ..
                }) = removed
                {
                    self.command_stream_ended(number, request, answered);
                }
                return;
            }
        };
        for frame in frames {
            if frame.connection != number {
                self.stats.stale_frames_dropped += 1;
                continue;
            }
            let Some(GatewayStream::Command {
                request, answered, ..
            }) = self
                .connections
                .get_mut(&number)
                .and_then(|streams| streams.streams.get_mut(&stream_id))
            else {
                return;
            };
            if *answered {
                self.stats.stale_frames_dropped += 1;
                continue;
            }
            let request = *request;
            let output = match frame.message {
                LinkMessage::CommandReply(reply) if reply.request_id == request => {
                    GatewayOutput::CommandReply {
                        connection: number,
                        reply,
                    }
                }
                LinkMessage::StreamRefused(refusal) => GatewayOutput::CommandStreamFailed {
                    connection: number,
                    request,
                    failure: CommandStreamFailure::Refused(refusal),
                },
                _ => {
                    self.stats.stale_frames_dropped += 1;
                    continue;
                }
            };
            *answered = true;
            self.emit(output);
        }
    }

    /// A command stream ended: one with no reply hands its call back as cut,
    /// since it may have reached the daemon.
    pub(super) fn command_stream_ended(
        &mut self,
        number: ConnectionNumber,
        request: RequestId,
        answered: bool,
    ) {
        if !answered {
            self.command_failed(number, request, CommandStreamFailure::Cut);
        }
    }
}
