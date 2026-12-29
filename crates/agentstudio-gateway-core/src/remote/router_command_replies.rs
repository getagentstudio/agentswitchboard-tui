//! Reading the daemon's reply to one command call into the command machine's answer (M4,
//! R43, R44, R50). The Router's reply is read only for what the machine acts on: a receipt's
//! event number and the state the Router holds the request in (R62), "staging" with the
//! stage's id and expiry, a piece taken, a cancelled stage, and the status question's four
//! answers. The reply itself goes back to the screen as the Router wrote it.
//!
//! An answer with no receipt to settle on is read as the nearest honest one: a refusal the
//! Router did not record, or an answer about another request (a queued entry being delivered
//! or already placed), left no effect of this command, so it is not admitted; a stop sent
//! while the Router's disk could not record it may have happened, so its fate stays unknown.

use std::time::Duration;

use agentstudio_link_core::CommandStreamFailure;
use agentstudio_link_core::{CallAnswer, CallStep, RouterCommandState};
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
    // Preserve the raw version ending for drive_on_link. It is final even
    // during staging, so a status answer must never replace it.
    if kind(reply) == Some("olderRouter") {
        return CallAnswer::OlderRouter;
    }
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
            match (receipt, ending.and_then(ending_state)) {
                (Some(receipt), Some(state)) => CallAnswer::OnRecord {
                    receipt: EventNumber(receipt),
                    state,
                },
                (None, _) if ending.and_then(kind) == Some("stopRequestedRecordingUnavailable") => {
                    CallAnswer::Unavailable
                }
                // An ending with a receipt the gateway cannot place leaves the fate open.
                (Some(_), None) => CallAnswer::Unavailable,
                (None, _) => CallAnswer::Refused(CommandRefusalReason::NotAdmitted),
            }
        }
        Some("refused") => CallAnswer::Refused(CommandRefusalReason::NotAdmitted),
        _ => CallAnswer::Unavailable,
    }
}

/// The state the Router records a decided command's receipt in (`CommandEnding`, R62): a stop,
/// a rename, a fork and a queue change are received and ended at once; a started or steered
/// prompt is placed, never "ran"; a recorded refusal keeps its reason.
fn ending_state(ending: &Value) -> Option<RouterCommandState> {
    use switchboard_session_calls::CommandEnding as Ending;
    // The old panel's receipts and refusal codes unknown to this pin still carry a state.
    let Ok(decision) = serde_json::from_value::<Ending>(ending.clone()) else {
        return match kind(ending)? {
            "sideChatAnswered" | "sideChatClosed" => Some(RouterCommandState::Ended),
            "refused" => Some(RouterCommandState::Refused {
                reason: ending.get("reason")?.as_str()?.to_owned(),
            }),
            _ => None,
        };
    };
    Some(match decision {
        Ending::Received { .. } => RouterCommandState::Received,
        Ending::Queued { .. } => RouterCommandState::Queued,
        Ending::Started { .. } | Ending::Steered { .. } | Ending::CompactionStarted { .. } => {
            RouterCommandState::Placed
        }
        Ending::MayHaveHappened { .. } => RouterCommandState::MayHaveHappened,
        Ending::StopRequested { .. }
        | Ending::QueueChanged { .. }
        | Ending::Renamed { .. }
        | Ending::Forked { .. }
        | Ending::Closed { .. }
        | Ending::Reopened { .. }
        | Ending::Archived { .. } => RouterCommandState::Ended,
        Ending::Refused { .. } => RouterCommandState::Refused {
            reason: ending.get("reason")?.as_str()?.to_owned(),
        },
        Ending::StopRequestedRecordingUnavailable { .. }
        | Ending::BeingDelivered { .. }
        | Ending::AlreadyPlaced { .. } => return None,
    })
}

/// How the Router says a request on record stands (`RequestStanding`, R62): all twelve
/// standings, each its own state. Only a standing outside the Router's contract leaves the fate
/// open, never read as another state.
fn standing_state(outcome: &Value) -> Option<RouterCommandState> {
    Some(match outcome.get("standing")?.as_str()? {
        "received" => RouterCommandState::Received,
        "queued" => RouterCommandState::Queued,
        "paused" => RouterCommandState::Paused,
        "mayHaveHappened" => RouterCommandState::MayHaveHappened,
        "placed" => RouterCommandState::Placed,
        "seenAtAgent" => RouterCommandState::SeenAtAgent,
        "ended" => RouterCommandState::Ended,
        "failedBeforeEffect" => RouterCommandState::FailedBeforeEffect,
        "cancelled" => RouterCommandState::Cancelled,
        "pulledBack" => RouterCommandState::PulledBack,
        "expired" => RouterCommandState::Expired,
        "refused" => RouterCommandState::Refused {
            reason: outcome
                .get("refusal")
                .and_then(Value::as_str)
                .unwrap_or("refused")
                .to_owned(),
        },
        _ => return None,
    })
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
                Some("onRecord") => {
                    let receipt = outcome
                        .and_then(|outcome| outcome.get("eventNumber"))
                        .and_then(Value::as_u64);
                    match (receipt, outcome.and_then(standing_state)) {
                        (Some(receipt), Some(state)) => CallAnswer::OnRecord {
                            receipt: EventNumber(receipt),
                            state,
                        },
                        _ => CallAnswer::Unavailable,
                    }
                }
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
/// refusal. It has no receipt; the read settles on record at event 0, ended.
fn body_range_answer(reply: &Value) -> CallAnswer {
    match kind(reply) {
        Some("ok") => CallAnswer::OnRecord {
            receipt: EventNumber(0),
            state: RouterCommandState::Ended,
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
