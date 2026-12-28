use crate::{
    backend_port::COMMAND_CALL_BUDGET,
    drive_types::{
        BodyRangeState, CommandKind, CommandLifecycle, CommandReplyOrigin, DriveEffect,
        DriveRejection, TrackedCommand,
    },
};
use agentstudio_gateway_contract::{
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandOutcome as Outcome,
        SessionCommandResult, SessionCommandStatusArguments,
    },
    session_contract::SessionRef,
};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct CommandBook {
    pub commands: BTreeMap<String, TrackedCommand>,
    pub ranges: BTreeMap<String, BodyRangeState>,
}

enum Progress {
    Settled,
    Active,
    Pollable,
}

fn command_progress(entry: &TrackedCommand) -> Progress {
    match &entry.lifecycle {
        CommandLifecycle::Submitting => Progress::Active,
        CommandLifecycle::UncertainTransport { .. } => Progress::Pollable,
        CommandLifecycle::Wire(outcome) => match outcome {
            Outcome::OnRecord { .. }
            | Outcome::NotAdmitted
            | Outcome::Refused { .. }
            | Outcome::Cancelled
            | Outcome::Read
            | Outcome::NotTaken { .. } => Progress::Settled,
            Outcome::Waiting | Outcome::InFlight | Outcome::Staging | Outcome::CheckingStatus => {
                Progress::Active
            }
            Outcome::UnknownCommand
            | Outcome::Unknown { .. }
            | Outcome::CannotTellYet
            | Outcome::Unreachable => Progress::Pollable,
        },
    }
}

impl TrackedCommand {
    pub fn stopping_turn(&self, target: &SessionRef, turn: Option<&str>) -> bool {
        self.kind == CommandKind::Interrupt
            && self.target == *target
            && turn.is_some()
            && self.turn_id.as_deref() == turn
            && is_unresolved(self)
    }
}

fn is_unresolved(entry: &TrackedCommand) -> bool {
    !matches!(command_progress(entry), Progress::Settled)
}

fn pulled_back_text(router_reply: Option<&serde_json::Value>) -> Option<String> {
    let ending = router_reply?.get("ending")?;
    if ending.get("kind")?.as_str()? != "queueChanged" {
        return None;
    }
    let change = ending.get("change")?;
    if change.get("kind")?.as_str()? != "pulledBack" {
        return None;
    }
    let mut text = String::new();
    for part in change.get("parts")?.as_array()? {
        if part.get("kind")?.as_str()? == "attachment" {
            part.get("attachmentId")?.as_str()?;
            part.get("name")?.as_str()?;
            continue;
        }
        if part.get("kind")?.as_str()? != "text" {
            return None;
        }
        text.push_str(part.get("text")?.as_str()?);
    }
    (!text.is_empty()).then_some(text)
}

fn checking_status(entry: &TrackedCommand) -> bool {
    matches!(
        entry.lifecycle,
        CommandLifecycle::Wire(Outcome::CheckingStatus)
    )
}

// Only a definitive result from the original submission can supersede a live poll.
fn definitive_submit(outcome: &Outcome) -> bool {
    matches!(
        outcome,
        Outcome::OnRecord { .. }
            | Outcome::NotAdmitted
            | Outcome::Refused { .. }
            | Outcome::Cancelled
            | Outcome::Read
    )
}

impl CommandBook {
    pub fn submit(
        &mut self,
        command_id: String,
        arguments: SessionCommandArguments,
        kind: CommandKind,
        turn_id: Option<String>,
        returned_text: Option<String>,
    ) -> DriveEffect {
        if self.commands.contains_key(&command_id) {
            return DriveEffect::Rejected(DriveRejection::DuplicateCommandId { command_id });
        }
        let target = arguments.target.clone();
        let (kind, effect) = if let Some(turn) = &turn_id {
            if self.commands.values().any(|entry| {
                entry.target == target
                    && entry.turn_id.as_ref() == Some(turn)
                    && is_unresolved(entry)
            }) {
                return DriveEffect::Rejected(DriveRejection::DuplicateInFlightInterrupt {
                    target,
                    turn_id: turn.clone(),
                });
            }
            (
                CommandKind::Interrupt,
                DriveEffect::InterruptCommand {
                    arguments,
                    budget: COMMAND_CALL_BUDGET,
                },
            )
        } else {
            (
                kind,
                DriveEffect::SubmitCommand {
                    budget: if agentstudio_gateway_contract::session_command_wire::is_long_session_command(&arguments.request) {
                        crate::backend_port::LONG_COMMAND_CLIENT_BUDGET
                    } else { COMMAND_CALL_BUDGET },
                    arguments,
                },
            )
        };
        self.commands.insert(
            command_id.clone(),
            TrackedCommand {
                target,
                command_id,
                kind,
                turn_id,
                lifecycle: CommandLifecycle::Submitting,
                returned_text,
                router_reply: None,
                detached_reconciling: false,
            },
        );
        effect
    }

    fn unresolved(&mut self, target: &SessionRef, id: &str) -> Option<&mut TrackedCommand> {
        self.commands
            .get_mut(id)
            .filter(|entry| entry.target == *target && is_unresolved(entry))
    }

    pub fn answer(
        &mut self,
        target: &SessionRef,
        origin: CommandReplyOrigin,
        result: SessionCommandResult,
    ) {
        let Some(entry) = self.unresolved(target, &result.command_id) else {
            return;
        };
        match origin {
            CommandReplyOrigin::Submit
                if checking_status(entry) && !definitive_submit(&result.outcome) =>
            {
                return;
            }
            CommandReplyOrigin::StatusCheck if entry.lifecycle == CommandLifecycle::Submitting => {
                return;
            }
            _ => {}
        }
        // A refused status query says nothing about the original submission.
        if let (CommandReplyOrigin::StatusCheck, Outcome::NotTaken { reason }) =
            (origin, &result.outcome)
        {
            entry.lifecycle = CommandLifecycle::UncertainTransport {
                cause: format!("status check not taken: {reason:?}"),
            };
            return;
        }
        if result.returned_text.is_some() {
            entry.returned_text = result.returned_text;
        }
        if matches!(result.outcome, Outcome::OnRecord { .. }) && entry.returned_text.is_none() {
            entry.returned_text = pulled_back_text(result.router_reply.as_ref());
        }
        entry.router_reply = result.router_reply;
        entry.lifecycle = CommandLifecycle::Wire(result.outcome);
    }

    pub fn fail(
        &mut self,
        target: &SessionRef,
        id: &str,
        origin: CommandReplyOrigin,
        cause: String,
    ) {
        let Some(entry) = self.unresolved(target, id) else {
            return;
        };
        let applies = match origin {
            CommandReplyOrigin::Submit => !checking_status(entry),
            CommandReplyOrigin::StatusCheck => checking_status(entry),
        };
        if applies {
            entry.lifecycle = CommandLifecycle::UncertainTransport { cause };
        }
    }

    pub fn poll(&mut self, target: &SessionRef) -> Vec<DriveEffect> {
        self.commands
            .values_mut()
            .filter(|entry| {
                entry.target == *target && matches!(command_progress(entry), Progress::Pollable)
            })
            .map(|entry| {
                entry.lifecycle = CommandLifecycle::Wire(Outcome::CheckingStatus);
                DriveEffect::CheckCommandStatus {
                    arguments: SessionCommandStatusArguments {
                        target: target.clone(),
                        command_id: entry.command_id.clone(),
                    },
                    budget: COMMAND_CALL_BUDGET,
                }
            })
            .collect()
    }

    pub fn detach(&mut self, target: &SessionRef) {
        for entry in self
            .commands
            .values_mut()
            .filter(|entry| entry.target == *target && is_unresolved(entry))
        {
            entry.detached_reconciling = true;
        }
    }

    pub fn read(&mut self, arguments: SessionBodyRangeArguments) -> DriveEffect {
        if matches!(
            self.ranges.get(&arguments.command_id),
            Some(BodyRangeState::InFlight { .. })
        ) {
            return DriveEffect::Rejected(DriveRejection::DuplicateBodyRangeId {
                command_id: arguments.command_id,
            });
        }
        self.ranges.insert(
            arguments.command_id.clone(),
            BodyRangeState::InFlight {
                target: arguments.target.clone(),
            },
        );
        DriveEffect::ReadBodyRange {
            arguments,
            budget: COMMAND_CALL_BUDGET,
        }
    }

    pub fn finish_read(
        &mut self,
        target: SessionRef,
        reply: Result<SessionCommandResult, (String, String)>,
    ) {
        let id = match &reply {
            Ok(result) => &result.command_id,
            Err((id, _)) => id,
        };
        if let Some(state) = self.ranges.get_mut(id)
            && matches!(&*state, BodyRangeState::InFlight { target: owner } if owner == &target)
        {
            *state = match reply {
                Ok(result) => BodyRangeState::Ready { target, result },
                Err((_, cause)) => BodyRangeState::Failed { target, cause },
            };
        }
    }
}

#[cfg(test)]
#[path = "command_tracking_test.rs"]
mod tests;
