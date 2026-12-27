//! The bridge's command calls (M4, gw/DEL-05): one Router command call for
//! each command call or stage piece the link admits, each its own task on the
//! runtime, never under the link's lock. A call is made once and never sent
//! again (R42): an unreachable Router, an error status or a reply the daemon
//! cannot read leaves the command's fate unknown, and the link is told so.
//! When the connection closes, every call still in flight is aborted, which
//! drops its Router connection; nothing is resent.
//!
//! A stage piece carries no byte offset on the link, but the Router's append
//! names one. The bridge keeps, per connection and stage, the piece number it
//! expects next and the bytes already sent, so each piece goes at its exact
//! offset (R50). A stage's pieces come one at a time, each after the last was
//! answered, so the offset advances when a piece is sent. A child of
//! `router_read_bridge`, so it works on the bridge's own state.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use agentstudio_link_quiche::{CommandAnswer, CommandKey, DaemonCommand, LinkSerial};
use agentstudio_link_wire::{
    CommandCall, CommandCallKind, CommandPiece, CommandRefusalReason, CommandWireOutcome,
    WorkspaceTicketBytes,
};
use tokio::task::AbortHandle;

use super::{DaemonSlot, RouterReadBridge};
use crate::router_command_shapes::{
    command_outcome, command_request, command_tool, named_stage, piece_request,
};
use crate::router_http_client::{ReaderSessionId, RouterCommandTool, RouterCredential};

/// The most open stages the bridge tracks across its connections; a stage
/// past this is refused for want of room (A34).
pub const MAX_STAGE_CURSORS: usize = 256;

/// Where the bridge hands each command's answer: the daemon it serves.
pub(crate) type CommandAnswerSink = Arc<dyn Fn(DaemonCommand) + Send + Sync>;

/// Where a stage's next piece goes: its number and its byte offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StageCursor {
    next_seq: u32,
    next_offset: u64,
}

/// A connection's stage, by the Router's stage id.
type StageKey = (LinkSerial, String);

/// The bridge's command state: calls in flight and open stages' cursors.
pub(crate) struct CommandCalls {
    tasks: HashMap<CommandKey, AbortHandle>,
    cursors: HashMap<StageKey, StageCursor>,
    answers: CommandAnswerSink,
}

impl CommandCalls {
    pub(crate) fn new(daemon: DaemonSlot) -> Self {
        Self {
            tasks: HashMap::new(),
            cursors: HashMap::new(),
            answers: Arc::new(move |command| {
                if let Some(daemon) = daemon.get() {
                    daemon.send(command);
                }
            }),
        }
    }

    /// Lets go of finished calls' handles.
    pub(crate) fn forget_finished(&mut self) {
        self.tasks.retain(|_, task| !task.is_finished());
    }

    /// True while a call under `command` has not finished. The link finds a
    /// later answer's stream by its key, so a second call under a key still
    /// in flight is refused, never sent.
    fn in_flight(&self, command: CommandKey) -> bool {
        self.tasks
            .get(&command)
            .is_some_and(|task| !task.is_finished())
    }

    /// The offset `piece` goes at and the cursor after it, or why it cannot
    /// go: a piece out of order, or a new stage with no room left.
    fn place_piece(
        &self,
        stage: &StageKey,
        piece: &CommandPiece,
    ) -> Result<(u64, StageCursor), CommandRefusalReason> {
        let at = match self.cursors.get(stage) {
            Some(cursor) if cursor.next_seq == piece.stage_seq => *cursor,
            Some(_) => return Err(CommandRefusalReason::BadRequest),
            None if piece.stage_seq != 0 => return Err(CommandRefusalReason::BadRequest),
            None if self.cursors.len() >= MAX_STAGE_CURSORS => {
                return Err(CommandRefusalReason::NoRoom);
            }
            None => StageCursor {
                next_seq: 0,
                next_offset: 0,
            },
        };
        let length = u64::try_from(piece.payload.len()).ok();
        let next = at
            .next_seq
            .checked_add(1)
            .zip(length.and_then(|length| at.next_offset.checked_add(length)))
            .map(|(next_seq, next_offset)| StageCursor {
                next_seq,
                next_offset,
            })
            .ok_or(CommandRefusalReason::BadRequest)?;
        Ok((at.next_offset, next))
    }
}

fn refused(reason: CommandRefusalReason) -> CommandAnswer {
    CommandAnswer::Now(CommandWireOutcome::Refused(reason))
}

impl RouterReadBridge {
    /// The credential and reader a call on `link` goes with, when the ticket
    /// that admitted it is one the Router reads.
    fn command_credential(
        link: LinkSerial,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> Option<(RouterCredential, ReaderSessionId)> {
        let credential =
            ticket.and_then(|ticket| RouterCredential::from_ticket_bytes(ticket.as_bytes()))?;
        Some((credential, Self::reader(link)?))
    }

    /// Starts one admitted command call; it is answered later.
    pub(crate) fn start_command(
        &mut self,
        command: CommandKey,
        call: &CommandCall,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        if self.commands.in_flight(command) {
            return refused(CommandRefusalReason::BadRequest);
        }
        let Ok(mut body) = command_request(&call.arguments, &self.machine_id, &call.session) else {
            return refused(CommandRefusalReason::BadRequest);
        };
        if self.legacy_links.contains(&command.link)
            && (call.kind == CommandCallKind::SettingsChange
                || body
                    .pointer("/verb/kind")
                    .and_then(serde_json::Value::as_str)
                    == Some("attachment")
                || body.get("attachments").is_some()
                || body
                    .pointer("/action/parts")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|parts| parts.iter().any(|p| p.get("attachmentId").is_some())))
        {
            return refused(CommandRefusalReason::BadRequest);
        }
        if call.kind == CommandCallKind::SettingsChange
            && serde_json::from_value::<
                switchboard_session_calls::session_client::SettingsChangeRequest,
            >(body.clone())
            .is_err()
        {
            return refused(CommandRefusalReason::BadRequest);
        }
        self.apply_version(command.link, &mut body);
        let Some((credential, reader)) = Self::command_credential(command.link, ticket) else {
            return refused(CommandRefusalReason::NotAdmitted);
        };
        if matches!(
            call.kind,
            CommandCallKind::StageFinalize | CommandCallKind::StageCancel
        ) && let Some(stage) = named_stage(&call.arguments)
        {
            // No piece follows a finalize or cancel: the stage's cursor goes.
            self.commands.cursors.remove(&(command.link, stage));
        }
        self.dispatch_command(command, command_tool(call.kind), body, credential, reader)
    }

    /// Starts one admitted stage piece at its exact offset; it is answered
    /// later.
    pub(crate) fn start_piece(
        &mut self,
        command: CommandKey,
        piece: &CommandPiece,
        ticket: Option<&WorkspaceTicketBytes>,
    ) -> CommandAnswer {
        if self.commands.in_flight(command) {
            return refused(CommandRefusalReason::BadRequest);
        }
        let stage = (command.link, piece.stage_id.clone());
        let (offset, next) = match self.commands.place_piece(&stage, piece) {
            Ok(placed) => placed,
            Err(reason) => return refused(reason),
        };
        let Ok(mut body) = piece_request(piece, offset, &self.machine_id, &piece.session) else {
            return refused(CommandRefusalReason::BadRequest);
        };
        self.apply_version(command.link, &mut body);
        let Some((credential, reader)) = Self::command_credential(command.link, ticket) else {
            return refused(CommandRefusalReason::NotAdmitted);
        };
        self.commands.cursors.insert(stage, next);
        self.dispatch_command(
            command,
            RouterCommandTool::StageAppend,
            body,
            credential,
            reader,
        )
    }

    /// Calls the Router once on its own task and answers the link with how
    /// it went.
    fn dispatch_command(
        &mut self,
        command: CommandKey,
        tool: RouterCommandTool,
        body: serde_json::Value,
        credential: RouterCredential,
        reader: ReaderSessionId,
    ) -> CommandAnswer {
        self.forget_finished();
        self.counters
            .command_calls_started
            .fetch_add(1, Ordering::SeqCst);
        let client = self.client.clone();
        let answers = self.commands.answers.clone();
        let task = self.runtime.spawn(async move {
            let reply = client.call_command(tool, &body, &credential, &reader).await;
            let outcome = command_outcome(reply);
            answers(DaemonCommand::AnswerCommand { command, outcome });
        });
        // A key still in flight was refused before this, so nothing here is
        // replaced and every call stays abortable.
        self.commands.tasks.insert(command, task.abort_handle());
        CommandAnswer::Later
    }

    /// Aborts `link`'s calls still in flight, dropping their Router
    /// connections, and lets go of its stages' cursors.
    pub(crate) fn close_commands_on(&mut self, link: LinkSerial) {
        let counters = self.counters.clone();
        self.commands.tasks.retain(|key, task| {
            if key.link != link {
                return true;
            }
            if !task.is_finished() {
                counters
                    .command_calls_aborted
                    .fetch_add(1, Ordering::SeqCst);
            }
            task.abort();
            false
        });
        self.commands
            .cursors
            .retain(|(stage_link, _), _| *stage_link != link);
    }
}

#[cfg(test)]
#[path = "router_command_bridge_test.rs"]
mod tests;
