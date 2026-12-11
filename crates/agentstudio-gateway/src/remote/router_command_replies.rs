//! Reading the daemon's reply to one command call into the command machine's answer (M4,
//! R43, R44, R50). The Router's reply is read only for what the machine acts on: a receipt's
//! event number, "staging" with the stage's id and expiry, a piece taken, a cancelled stage,
//! and the status question's four answers. The reply itself goes back to the screen as the
//! Router wrote it.
//!
//! An answer with no receipt to settle on is read as the nearest honest one: a refusal the
//! Router did not record, or an answer about another request (a queued entry being delivered
//! or already placed), left no effect of this command, so it is not admitted; a stop sent
//! while the Router's disk could not record it may have happened, so its fate stays unknown.

use std::time::Duration;

use agentstudio_link_core::{CallAnswer, CallStep};
use agentstudio_link_quiche::CommandStreamFailure;
use agentstudio_link_wire::{CommandRefusalReason, CommandWireOutcome, EventNumber};
use serde_json::Value;

/// One call's answer and the Router's reply, when it gave one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReadReply {
    pub(crate) answer: CallAnswer,
    pub(crate) router_reply: Option<Value>,
}

/// The answer to `step` the daemon gave as `outcome`; `now_unix_ms` dates a stage's expiry.
pub(crate) fn read_reply(
    step: &CallStep,
    outcome: &CommandWireOutcome,
    now_unix_ms: u64,
) -> ReadReply {
    match outcome {
        CommandWireOutcome::Refused(reason) => ReadReply {
            answer: CallAnswer::Refused(*reason),
            router_reply: None,
        },
        CommandWireOutcome::Unavailable => ReadReply {
            answer: CallAnswer::Unavailable,
            router_reply: None,
        },
        CommandWireOutcome::Answered(reply) => {
            match serde_json::from_slice::<Value>(reply.as_bytes()) {
                Ok(router_reply) => ReadReply {
                    answer: answer_of(step, &router_reply, now_unix_ms),
                    router_reply: Some(router_reply),
                },
                // A reply the gateway cannot read leaves the command's fate unknown.
                Err(_) => ReadReply {
                    answer: CallAnswer::Unavailable,
                    router_reply: None,
                },
            }
        }
    }
}

/// The answer a call that never had a reply stands for: one that never reached the daemon is
/// refused for want of room (nothing happened); one cut on the way may have happened.
pub(crate) fn failed_call_answer(failure: CommandStreamFailure) -> CallAnswer {
    match failure {
        CommandStreamFailure::NotSent | CommandStreamFailure::Refused(_) => {
            CallAnswer::Refused(CommandRefusalReason::NoRoom)
        }
        CommandStreamFailure::Cut => CallAnswer::Unavailable,
    }
}

fn kind(value: &Value) -> Option<&str> {
    value.get("kind").and_then(Value::as_str)
}

fn answer_of(step: &CallStep, reply: &Value, now_unix_ms: u64) -> CallAnswer {
    match step {
        CallStep::Submit | CallStep::Interrupt | CallStep::StageFinalize { .. } => {
            command_answer(reply)
        }
        CallStep::StageBegin { .. }
        | CallStep::StagePiece { .. }
        | CallStep::StageCancel { .. } => stage_answer(step, reply, now_unix_ms),
        CallStep::Status => status_answer(reply),
        CallStep::BodyRange => body_range_answer(reply),
    }
}

/// A command's reply (`CommandResponse`).
fn command_answer(reply: &Value) -> CallAnswer {
    match kind(reply) {
        Some("answered") => {
            let ending = reply.get("ending");
            let receipt = ending
                .and_then(|ending| ending.get("eventNumber"))
                .and_then(Value::as_u64);
            match (receipt, ending.and_then(kind)) {
                (Some(receipt), _) => CallAnswer::OnRecord {
                    receipt: EventNumber(receipt),
                },
                (None, Some("stopRequestedRecordingUnavailable")) => CallAnswer::Unavailable,
                (None, _) => CallAnswer::Refused(CommandRefusalReason::NotAdmitted),
            }
        }
        Some("refused") => CallAnswer::Refused(CommandRefusalReason::NotAdmitted),
        _ => CallAnswer::Unavailable,
    }
}

/// A stage step's reply (`StageResponse`).
fn stage_answer(step: &CallStep, reply: &Value, now_unix_ms: u64) -> CallAnswer {
    match (step, kind(reply)) {
        (CallStep::StageBegin { .. }, Some("staging")) => {
            let stage_id = reply.get("stageId").and_then(Value::as_str);
            let expires_at_ms = reply.get("expiresAtMs").and_then(Value::as_u64);
            match (stage_id, expires_at_ms) {
                (Some(stage_id), Some(expires_at_ms)) => CallAnswer::Staging {
                    stage_id: stage_id.to_owned(),
                    expires_in: Duration::from_millis(expires_at_ms.saturating_sub(now_unix_ms)),
                },
                _ => CallAnswer::Unavailable,
            }
        }
        (CallStep::StagePiece { .. }, Some("staging")) => CallAnswer::PieceTaken,
        (_, Some("cancelled")) => CallAnswer::StageCancelled,
        (_, Some("command")) => match reply.get("response").map(command_answer) {
            // A begin the Router decided as a whole command (a repeat of a request already
            // on record) has no stage to fill: its fate is asked about.
            Some(CallAnswer::OnRecord { .. }) | None => CallAnswer::Unavailable,
            Some(answer) => answer,
        },
        _ => CallAnswer::Unavailable,
    }
}

/// A status question's reply (`RequestStatusResponse`): one of the four honest answers.
fn status_answer(reply: &Value) -> CallAnswer {
    match kind(reply) {
        Some("answered") => {
            let outcome = reply.get("outcome");
            match outcome.and_then(kind) {
                Some("onRecord") => outcome
                    .and_then(|outcome| outcome.get("eventNumber"))
                    .and_then(Value::as_u64)
                    .map_or(CallAnswer::Unavailable, |receipt| CallAnswer::OnRecord {
                        receipt: EventNumber(receipt),
                    }),
                Some("notAdmitted") => CallAnswer::NotAdmitted,
                Some("cannotTellYet") => CallAnswer::CannotTellYet,
                _ => CallAnswer::Unavailable,
            }
        }
        Some("refused") => CallAnswer::Refused(CommandRefusalReason::NotAdmitted),
        _ => CallAnswer::Unavailable,
    }
}

/// A body range read's reply: answered when the Router read it, a refusal for its one
/// refusal. It has no receipt; the read settles on record at event 0.
fn body_range_answer(reply: &Value) -> CallAnswer {
    match kind(reply) {
        Some("ok") => CallAnswer::OnRecord {
            receipt: EventNumber(0),
        },
        Some("ending") if reply.get("ending").and_then(kind) == Some("refused") => {
            CallAnswer::Refused(CommandRefusalReason::NotAdmitted)
        }
        _ => CallAnswer::Unavailable,
    }
}

#[cfg(test)]
#[path = "router_command_replies_test.rs"]
mod tests;
