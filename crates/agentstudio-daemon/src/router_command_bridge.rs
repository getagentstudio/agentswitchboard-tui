//! The bridge's command calls (M4, gw/DEL-05): one Router command call for
//! each command call or stage piece the link admits, each its own task on the
//! runtime, never under the link's lock. A call is made once and never sent
//! again (R42): an unreachable Router, an error status or a reply the daemon
//! cannot read leaves the command's fate unknown, and the link is told so.
//! When the connection closes, every call still in flight is aborted, which
//! drops its Router connection; nothing is resent.
//!
//! Reserve a piece while its append is in flight. Only the Router's
//! acknowledgement moves the cursor. A repeated attachment begin can
//! establish the acknowledged position on a replacement connection.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use agentstudio_link_quiche::{CommandAnswer, CommandKey, DaemonCommand, LinkSerial};
use agentstudio_link_wire::{
    CommandCall, CommandCallKind, CommandPiece, CommandRefusalReason, CommandWireOutcome,
    WorkspaceTicketBytes,
};
use tokio::{sync::watch, task::AbortHandle};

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
    progress: Arc<Mutex<StageProgress>>,
    answers: CommandAnswerSink,
}

impl CommandCalls {
    pub(crate) fn new(daemon: DaemonSlot) -> Self {
        Self {
            tasks: HashMap::new(),
            progress: Default::default(),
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
}
#[derive(Default)]
struct StageProgress {
    issued: u64,
    cursors: HashMap<StageKey, StageCursor>,
    pending: HashMap<CommandKey, PendingStage>,
}
enum PendingStage {
    Begin(u64),
    Piece {
        stage: StageKey,
        next: StageCursor,
        issued: u64,
        cancel: watch::Sender<()>,
    },
}
impl StageProgress {
    fn issue(&mut self) -> u64 {
        self.issued = self.issued.wrapping_add(1);
        self.issued
    }
    fn close_stage(&mut self, key: &StageKey) {
        self.cursors.remove(key);
        self.pending
            .retain(|_, pending| !matches!(pending,PendingStage::Piece {stage,..} if stage==key));
    }
    // A begin does not identify its stage until the Router answers. Only an
    // append issued before that begin belongs to the attempt being replaced.
    fn complete(
        &mut self,
        command: CommandKey,
        reply: Option<&serde_json::Value>,
    ) -> Option<watch::Sender<()>> {
        let pending = self.pending.remove(&command)?;
        let value = reply?;
        let kind = value.get("kind").and_then(serde_json::Value::as_str);
        let stage = value.get("stageId").and_then(serde_json::Value::as_str);
        let bytes = value
            .get("receivedBytes")
            .and_then(serde_json::Value::as_u64);
        match pending {
            PendingStage::Begin(issued) => {
                let (Some("staging"), Some(id), Some(next_offset)) = (kind, stage, bytes) else {
                    return None;
                };
                if id.is_empty() || id.len() > 128 {
                    return None;
                }
                let next_seq = u32::try_from(
                    next_offset / agentstudio_link_wire::wire_limits::STAGE_PIECE_MAX_BYTES as u64,
                )
                .ok()?;
                let key = (command.link, id.to_owned());
                let prior = self.cursors.get(&key);
                if prior.is_none() && self.cursors.len() >= MAX_STAGE_CURSORS
                    || prior.is_some_and(|at| at.next_offset > next_offset)
                {
                    return None;
                }
                let piece = self.pending.values().find_map(|entry| match entry {
                    PendingStage::Piece {
                        stage,
                        issued,
                        cancel,
                        ..
                    } if stage == &key => Some((*issued, cancel)),
                    _ => None,
                });
                if piece.is_some_and(|(order, _)| order > issued) {
                    return None;
                }
                if prior.is_none_or(|at| at.next_offset < next_offset) {
                    self.cursors.insert(
                        key,
                        StageCursor {
                            next_seq,
                            next_offset,
                        },
                    );
                }
                if let Some((_, cancel)) = piece {
                    cancel.send_replace(());
                    return Some(cancel.clone());
                }
            }
            PendingStage::Piece {
                stage: key, next, ..
            } => {
                if (kind == Some("pieceTaken")
                    || (kind == Some("staging")
                        && stage == Some(key.1.as_str())
                        && bytes == Some(next.next_offset)))
                    && self
                        .cursors
                        .get(&key)
                        .is_some_and(|at| at.next_offset < next.next_offset)
                {
                    self.cursors.insert(key, next);
                }
            }
        }
        None
    }
    /// The offset `piece` goes at and the cursor after it, or why it cannot
    /// go: a piece out of order, or a new stage with no room left.
    fn place_piece(
        &self,
        stage: &StageKey,
        piece: &CommandPiece,
    ) -> Result<(u64, StageCursor), CommandRefusalReason> {
        if self
            .pending
            .values()
            .any(|pending| matches!(pending,PendingStage::Piece {stage:key,..} if key==stage))
        {
            return Err(CommandRefusalReason::BadRequest);
        }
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
        if call.kind == CommandCallKind::AccountSwitch
            && serde_json::from_value::<
                switchboard_session_calls::session_account::SessionAccountSwitchRequest,
            >(body.clone())
            .is_err()
        {
            return refused(CommandRefusalReason::BadRequest);
        }
        if self
            .link_versions
            .get(&command.link)
            .is_some_and(|v| v.0 == 1)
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
            self.commands
                .progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .close_stage(&(command.link, stage));
        } else if call.kind == CommandCallKind::StageBegin
            && body
                .pointer("/verb/kind")
                .and_then(serde_json::Value::as_str)
                == Some("attachment")
        {
            let mut progress = self
                .commands
                .progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let issued = progress.issue();
            progress
                .pending
                .insert(command, PendingStage::Begin(issued));
        }
        self.dispatch_command(
            command,
            command_tool(call.kind),
            body,
            credential,
            reader,
            None,
        )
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
        let mut progress = self
            .commands
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (offset, next) = match progress.place_piece(&stage, piece) {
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
        progress
            .cursors
            .entry(stage.clone())
            .or_insert(StageCursor {
                next_seq: 0,
                next_offset: 0,
            });
        let issued = progress.issue();
        let (cancel, stopped) = watch::channel(());
        progress.pending.insert(
            command,
            PendingStage::Piece {
                stage,
                next,
                issued,
                cancel,
            },
        );
        drop(progress);
        self.dispatch_command(
            command,
            RouterCommandTool::StageAppend,
            body,
            credential,
            reader,
            Some(stopped),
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
        mut stopped: Option<watch::Receiver<()>>,
    ) -> CommandAnswer {
        self.forget_finished();
        self.counters
            .command_calls_started
            .fetch_add(1, Ordering::SeqCst);
        let client = self.client.clone();
        let answers = self.commands.answers.clone();
        let progress = self.commands.progress.clone();
        let task = self.runtime.spawn(async move {
            // Drop the HTTP future (and its connection driver) before releasing
            // the piece reservation. Keep the receiver until that release.
            let request = client.call_command(tool, &body, &credential, &reader);
            let reply = if let Some(stop) = &mut stopped {
                tokio::select! {
                    biased;
                    _ = stop.changed() => {
                        progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pending.remove(&command);
                        // The append may already be stored. End the call before
                        // releasing the repeated begin, without claiming refusal.
                        answers(DaemonCommand::AnswerCommand {
                            command,
                            outcome: CommandWireOutcome::Unavailable,
                        });
                        return;
                    }
                    result = request => result,
                }
            } else {
                request.await
            };
            if matches!(
                tool,
                RouterCommandTool::StageAppend | RouterCommandTool::StageBegin
            ) {
                let value = reply
                    .as_ref()
                    .ok()
                    .and_then(|raw| serde_json::from_str(raw.as_str()).ok());
                let cancelled = progress
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .complete(command, value.as_ref());
                if let Some(cancelled) = cancelled {
                    cancelled.closed().await;
                }
            }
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
        let mut progress = self
            .commands
            .progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        progress.pending.retain(|key, _| key.link != link);
        progress
            .cursors
            .retain(|(stage_link, _), _| *stage_link != link);
    }
}

#[cfg(test)]
#[path = "router_command_bridge_test.rs"]
mod tests;
