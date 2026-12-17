//! What the screen is told about one command (M4): the command machine's state or ending,
//! read as the driving tools' outcome, with the prompt's text once the machine gives it back
//! (R44) and the Router's last reply. Each command's view is watched by the calls waiting on
//! it, which answer once it is final, once its text came back, or at the call bound (A17).

use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, CommandRefusalCause, SessionCommandOutcome, SessionCommandResult,
    UnknownCommandCause,
};
use agentstudio_link_core::{CommandSettlement, CommandState, SubmitRefusal, UnknownCause};
use agentstudio_link_wire::CommandRefusalReason;
use serde_json::Value;
use uuid::Uuid;

/// Which driving tool a command came from: a body range read ends as read, not on record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrivingTool {
    Command,
    BodyRange,
}

/// One command as the screen sees it now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CommandView {
    pub(crate) outcome: SessionCommandOutcome,
    pub(crate) returned_text: Option<String>,
    pub(crate) router_reply: Option<Value>,
    pub(crate) settled: bool,
}

impl CommandView {
    pub(crate) fn waiting() -> Self {
        Self {
            outcome: SessionCommandOutcome::Waiting,
            returned_text: None,
            router_reply: None,
            settled: false,
        }
    }

    pub(crate) fn not_taken(reason: CommandNotTakenReason) -> Self {
        Self {
            outcome: SessionCommandOutcome::NotTaken { reason },
            returned_text: None,
            router_reply: None,
            settled: true,
        }
    }

    pub(crate) fn unknown_command() -> Self {
        Self {
            outcome: SessionCommandOutcome::UnknownCommand,
            returned_text: None,
            router_reply: None,
            settled: true,
        }
    }

    /// True once a waiting submit call may answer: the command ended, or its text came back.
    pub(crate) fn answers_a_submit(&self) -> bool {
        self.settled || self.returned_text.is_some()
    }

    /// True once a waiting status call may answer: the question is no longer on the link.
    pub(crate) fn answers_a_status(&self) -> bool {
        self.settled
            || !matches!(
                self.outcome,
                SessionCommandOutcome::CheckingStatus | SessionCommandOutcome::Waiting
            )
    }

    pub(crate) fn result(&self, command_id: Uuid) -> SessionCommandResult {
        SessionCommandResult {
            command_id: command_id.hyphenated().to_string(),
            outcome: self.outcome.clone(),
            returned_text: self.returned_text.clone(),
            router_reply: self.router_reply.clone(),
        }
    }
}

/// A live command's state as an outcome.
pub(crate) fn state_outcome(state: CommandState) -> SessionCommandOutcome {
    match state {
        CommandState::PendingSend => SessionCommandOutcome::Waiting,
        CommandState::InFlight { .. } => SessionCommandOutcome::InFlight,
        CommandState::Staging => SessionCommandOutcome::Staging,
        CommandState::Unknown { cause } => SessionCommandOutcome::Unknown {
            cause: unknown_cause(cause),
        },
        CommandState::CheckingStatus { .. } => SessionCommandOutcome::CheckingStatus,
        CommandState::CannotTellYet => SessionCommandOutcome::CannotTellYet,
        CommandState::Unreachable => SessionCommandOutcome::Unreachable,
    }
}

/// A command's ending as an outcome.
pub(crate) fn settled_outcome(
    settlement: CommandSettlement,
    tool: DrivingTool,
) -> SessionCommandOutcome {
    match (settlement, tool) {
        (CommandSettlement::OnRecord { .. }, DrivingTool::BodyRange) => SessionCommandOutcome::Read,
        // The Router's state for the receipt reaches the screen in its reply, as written.
        (CommandSettlement::OnRecord { receipt, .. }, DrivingTool::Command) => {
            SessionCommandOutcome::OnRecord { receipt: receipt.0 }
        }
        (CommandSettlement::NotAdmitted, _) => SessionCommandOutcome::NotAdmitted,
        (CommandSettlement::Refused(reason), _) => SessionCommandOutcome::Refused {
            reason: refusal_cause(reason),
        },
        (CommandSettlement::Cancelled, _) => SessionCommandOutcome::Cancelled,
    }
}

fn unknown_cause(cause: UnknownCause) -> UnknownCommandCause {
    match cause {
        UnknownCause::LinkDropped => UnknownCommandCause::LinkDropped,
        UnknownCause::CallBoundPassed => UnknownCommandCause::CallBoundPassed,
        UnknownCause::RouterUnavailable => UnknownCommandCause::RouterUnavailable,
        UnknownCause::StageAbandoned => UnknownCommandCause::StageAbandoned,
    }
}

fn refusal_cause(reason: CommandRefusalReason) -> CommandRefusalCause {
    match reason {
        CommandRefusalReason::NotAdmitted => CommandRefusalCause::NotAdmitted,
        CommandRefusalReason::TicketRequired => CommandRefusalCause::TicketRequired,
        CommandRefusalReason::BadRequest => CommandRefusalCause::BadRequest,
        CommandRefusalReason::IdentityNotCurrent => CommandRefusalCause::IdentityNotCurrent,
        CommandRefusalReason::NoRoom => CommandRefusalCause::NoRoom,
    }
}

/// Why the machine did not take an action, as the screen is told.
pub(crate) fn not_taken_reason(refusal: SubmitRefusal) -> CommandNotTakenReason {
    match refusal {
        SubmitRefusal::ConflictingContent => CommandNotTakenReason::ConflictingContent,
        SubmitRefusal::AlreadySettled => CommandNotTakenReason::AlreadySettled,
        SubmitRefusal::TooManyCommands => CommandNotTakenReason::TooManyCommands,
        SubmitRefusal::EmptyPrompt => CommandNotTakenReason::EmptyPrompt,
        SubmitRefusal::TooManyStages => CommandNotTakenReason::TooManyStages,
        SubmitRefusal::NoRoom => CommandNotTakenReason::NoRoom,
        SubmitRefusal::InlineSized => CommandNotTakenReason::InlineSized,
    }
}
