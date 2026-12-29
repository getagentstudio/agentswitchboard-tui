//! The daemon link's command streams (M4, gw/DEL-05): each carries one
//! command call or one stage piece up and its one reply down. A command
//! stream opens only after the hello and the workspace ticket, as a read does;
//! at most `UPWARD_STREAM_SLOTS` are open at once (the offer machine refuses
//! one more at its header, so the call on it never reaches the daemon).
//!
//! The call is admitted against the ticket's grant before the source is
//! asked; a refusal is the reply, with nothing about the session. The source
//! is asked once and answers now or later (`DaemonCommand::AnswerCommand`);
//! nothing here ever asks it again (R42). The reply goes at rank 1 (R49) and
//! the stream finishes once it drains. A child of `daemon_link`, so it works
//! on the link's own state.

use agentstudio_link_wire::{
    CommandCall, CommandPiece, CommandRefusalReason, CommandReply, CommandWireOutcome,
    LinkFrameDecoder, LinkMessage, RequestId, SessionRef, StreamKind, StreamRefusal,
};

use super::{DaemonLink, DaemonStream, ScriptedSource};
use crate::daemon_source::{CommandAnswer, CommandKey};
use crate::link_transport::LinkTransport;

/// One upward command message: a call or a piece.
enum UpwardCommand<'message> {
    Call(&'message CommandCall),
    Piece(&'message CommandPiece),
}

impl UpwardCommand<'_> {
    fn request(&self) -> RequestId {
        match self {
            Self::Call(call) => call.request_id,
            Self::Piece(piece) => piece.request_id,
        }
    }

    fn session(&self) -> &SessionRef {
        match self {
            Self::Call(call) => &call.session,
            Self::Piece(piece) => &piece.session,
        }
    }
}

impl DaemonLink {
    /// A command stream opened: refused before the hello, without an
    /// accepted ticket, or past the upward slots; otherwise it waits for its
    /// one call or piece.
    pub(super) fn command_stream_opened(
        &mut self,
        stream_id: u64,
        decoder: LinkFrameDecoder,
        hello_done: bool,
        transport: &mut dyn LinkTransport,
    ) {
        if !hello_done {
            self.stats.refused_commands += 1;
            self.refuse_stream(stream_id, StreamRefusal::BeforeHello, transport);
            return;
        }
        if let Some(refusal) = self.ticket_refusal() {
            // Refused at once, never queued: no command waits on a ticket.
            self.stats.refused_commands += 1;
            self.stats.streams_refused_by_ticket += 1;
            self.refuse_stream(stream_id, refusal, transport);
            return;
        }
        if let Err(refusal) = self.offers.open_lane(stream_id, StreamKind::Command, None) {
            self.stats.refused_commands += 1;
            self.refuse_stream(stream_id, refusal, transport);
            return;
        }
        // Rank 1: a reply is never behind a page or live text (R49).
        transport.set_urgency(stream_id, 0);
        self.streams
            .insert(stream_id, DaemonStream::AwaitingCommand(decoder));
    }

    pub(super) fn command_call(
        &mut self,
        stream_id: u64,
        call: CommandCall,
        source: &mut dyn ScriptedSource,
    ) {
        self.stats.command_calls_taken += 1;
        self.serve_command(stream_id, UpwardCommand::Call(&call), source);
    }

    pub(super) fn command_piece(
        &mut self,
        stream_id: u64,
        piece: CommandPiece,
        source: &mut dyn ScriptedSource,
    ) {
        self.stats.command_pieces_taken += 1;
        self.serve_command(stream_id, UpwardCommand::Piece(&piece), source);
    }

    /// Admits one call or piece and asks the source once, or answers the
    /// refusal; the reply is written now or when the source answers.
    fn serve_command(
        &mut self,
        stream_id: u64,
        command: UpwardCommand<'_>,
        source: &mut dyn ScriptedSource,
    ) {
        let request = command.request();
        self.streams
            .insert(stream_id, DaemonStream::ServingCommand(request));
        if self.version_refused {
            self.write_command_reply(
                stream_id,
                request,
                CommandWireOutcome::Refused(CommandRefusalReason::BadRequest),
            );
            return;
        }
        if let Err(reason) = self.admit_command(command.session(), source) {
            self.stats.commands_refused_at_admission += 1;
            self.write_command_reply(stream_id, request, CommandWireOutcome::Refused(reason));
            return;
        }
        let key = CommandKey {
            link: self.serial,
            request,
        };
        let ticket = self.admitting_ticket().cloned();
        let answer = match command {
            UpwardCommand::Call(call) => source.call_command_on(key, call, ticket.as_ref()),
            UpwardCommand::Piece(piece) => {
                source.append_stage_piece_on(key, piece, ticket.as_ref())
            }
        };
        match answer {
            CommandAnswer::Now(outcome) => self.write_command_reply(stream_id, request, outcome),
            CommandAnswer::Later => {
                self.awaiting_command.insert(stream_id);
            }
        }
    }

    /// The ending of a call this connection's source answered later, written
    /// only on the stream still waiting for it.
    pub(super) fn answer_command(&mut self, command: CommandKey, outcome: CommandWireOutcome) {
        if command.link != self.serial {
            return;
        }
        let waiting = self.streams.iter().find_map(|(stream_id, stream)| {
            matches!(stream, DaemonStream::ServingCommand(request) if *request == command.request)
                .then_some(*stream_id)
        });
        if let Some(stream_id) = waiting
            && self.awaiting_command.remove(&stream_id)
        {
            self.write_command_reply(stream_id, command.request, outcome);
        }
    }

    /// Writes the call's one reply at rank 1 and finishes the stream once it
    /// drains.
    fn write_command_reply(
        &mut self,
        stream_id: u64,
        request: RequestId,
        outcome: CommandWireOutcome,
    ) {
        let bytes = self.encode(LinkMessage::CommandReply(CommandReply {
            request_id: request,
            outcome,
        }));
        if self.offers.enqueue(stream_id, bytes) {
            self.stats.command_replies_written += 1;
            self.finish_after_drain.insert(stream_id);
        }
    }
}

#[cfg(test)]
#[path = "daemon_command_streams_test.rs"]
mod tests;
