//! How the command machine asks what happened to a command (R42, R43): a
//! question, never a send. A command whose fate is unknown is asked about on
//! request and whenever the link comes up; a command the machine never took
//! (its gateway restarted, or forgot it) is held only to ask. A child of
//! `command_call_machine`.

use agentstudio_link_wire::SessionRef;

use super::{
    CommandCallMachine, CommandRecord, HeldAction, MAX_LIVE_COMMANDS, MAX_STATUS_CALLS_PER_COMMAND,
};
use crate::command_call_types::{CallStep, CommandId, CommandState, StatusAskRefusal};
use crate::upward_call_queue::QueuedCall;

impl CommandCallMachine {
    /// Asks what happened to a command whose fate is unknown. A question,
    /// never a send; asking again is harmless.
    pub fn ask_status(&mut self, command_id: CommandId) -> Result<(), StatusAskRefusal> {
        let record = self
            .commands
            .get(&command_id)
            .ok_or(StatusAskRefusal::UnknownCommand)?;
        match record.state {
            CommandState::Unknown { .. }
            | CommandState::CannotTellYet
            | CommandState::Unreachable => {}
            CommandState::PendingSend
            | CommandState::InFlight { .. }
            | CommandState::Staging
            | CommandState::CheckingStatus { .. } => return Err(StatusAskRefusal::NotUnknown),
        }
        if self.status_calls_on_link(command_id) >= MAX_STATUS_CALLS_PER_COMMAND {
            return Err(StatusAskRefusal::TooManyStatusQuestions);
        }
        let session = record.session.clone();
        self.queue_status(command_id, session);
        Ok(())
    }

    /// The command's status questions sent on this connection and not yet
    /// answered, past their bound or not: each can still settle it (R43).
    fn status_calls_on_link(&self, command_id: CommandId) -> usize {
        self.calls
            .values()
            .filter(|in_flight| {
                in_flight.command_id == command_id && in_flight.step == CallStep::Status
            })
            .count()
    }

    /// Asks the fate of `command_id` on `session`, held here or not (R42,
    /// R43). A command this machine never took (its gateway restarted, or
    /// forgot it) is held from now only to ask: it waits for its status
    /// question, the one call ever sent for it, and its answer settles it as
    /// any status answer does. Refused when the command already ended here,
    /// or when no room is left for one more.
    pub fn ask_status_of(
        &mut self,
        command_id: CommandId,
        session: SessionRef,
    ) -> Result<(), StatusAskRefusal> {
        if self.commands.contains_key(&command_id) {
            return self.ask_status(command_id);
        }
        if self.has_settled(command_id) {
            return Err(StatusAskRefusal::NotUnknown);
        }
        if self.commands.len() >= MAX_LIVE_COMMANDS {
            return Err(StatusAskRefusal::TooManyCommands);
        }
        self.commands.insert(
            command_id,
            CommandRecord {
                session: session.clone(),
                action: HeldAction::StatusOnly,
                state: CommandState::PendingSend,
                answer_by: None,
                text_returned: false,
            },
        );
        self.queue_status(command_id, session);
        Ok(())
    }

    /// Queues one status question, unless one is already queued or the
    /// command already holds the cap on the link. A sent question is never
    /// dropped to make room.
    pub(super) fn queue_status(&mut self, command_id: CommandId, session: SessionRef) {
        if self.status_calls_on_link(command_id) < MAX_STATUS_CALLS_PER_COMMAND
            && !self
                .queue
                .holds(command_id, |step| matches!(step, CallStep::Status))
        {
            self.queue.push(QueuedCall {
                command_id,
                session,
                step: CallStep::Status,
            });
        }
    }

    /// The link is up: every command whose fate is unknown, those cut by
    /// the last drop included, is asked about (R42). Asking is never a send.
    pub fn connection_up(&mut self) {
        self.connected = true;
        let unknown: Vec<(CommandId, SessionRef)> = self
            .commands
            .iter()
            .filter(|(_, record)| {
                matches!(
                    record.state,
                    CommandState::Unknown { .. }
                        | CommandState::CannotTellYet
                        | CommandState::Unreachable
                )
            })
            .map(|(command_id, record)| (*command_id, record.session.clone()))
            .collect();
        for (command_id, session) in unknown {
            self.queue_status(command_id, session);
        }
    }
}

#[cfg(test)]
#[path = "command_status_questions_test.rs"]
mod tests;
