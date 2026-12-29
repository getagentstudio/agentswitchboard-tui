//! How the command machine takes one call's answer (R43, R44, R50). A
//! receipt, a "not admitted", a refusal before the Router or a cancelled
//! stage settles the command whenever it comes, late ones included; a
//! status question that cannot tell or is not answered leaves it unknown;
//! a staged prompt's progress counts only while its stage is under way. A
//! child of `command_call_machine`.

use agentstudio_link_wire::RequestId;

use super::CommandCallMachine;
use crate::command_call_types::{
    AnswerRefusal, CallAnswer, CallStep, CommandEffect, CommandId, CommandSettlement, CommandState,
    UnknownCause,
};
use crate::link_instant::LinkInstant;
use crate::upward_call_queue::QueuedCall;

impl CommandCallMachine {
    /// One call's answer, read from the daemon's reply by the caller. An
    /// answer that does not fit its call's step changes nothing.
    pub fn on_answer(
        &mut self,
        call: RequestId,
        answer: CallAnswer,
        now: LinkInstant,
    ) -> Result<Vec<CommandEffect>, AnswerRefusal> {
        let in_flight = self.calls.get(&call).ok_or(AnswerRefusal::UnknownCall)?;
        let command_id = in_flight.command_id;
        let step = in_flight.step.clone();
        let state = self.state(command_id).ok_or(AnswerRefusal::UnknownCall)?;
        let staging = state == CommandState::Staging && !in_flight.timed_out;
        let this_status =
            matches!(state, CommandState::CheckingStatus { call: asked, .. } if asked == call);
        let this_inline =
            matches!(state, CommandState::InFlight { call: sent, .. } if sent == call);
        let mut effects = Vec::new();
        match (&step, answer) {
            (_, CallAnswer::OlderRouter) => {
                effects = self.settle(
                    command_id,
                    CommandSettlement::Refused(
                        agentstudio_link_wire::CommandRefusalReason::NotAdmitted,
                    ),
                );
            }
            (
                CallStep::Submit
                | CallStep::Interrupt
                | CallStep::BodyRange
                | CallStep::Status
                | CallStep::StageFinalize { .. },
                CallAnswer::OnRecord { receipt, state },
            ) => {
                effects = self.settle(command_id, CommandSettlement::OnRecord { receipt, state });
            }
            (CallStep::Status, CallAnswer::NotAdmitted) => {
                effects = self.settle(command_id, CommandSettlement::NotAdmitted);
            }
            (CallStep::StageCancel { .. }, CallAnswer::StageCancelled) => {
                effects = self.settle(command_id, CommandSettlement::Cancelled);
            }
            (
                CallStep::Submit
                | CallStep::Interrupt
                | CallStep::BodyRange
                | CallStep::StageBegin { .. },
                CallAnswer::Refused(reason),
            ) => effects = self.settle(command_id, CommandSettlement::Refused(reason)),
            (CallStep::Status, CallAnswer::CannotTellYet) => {
                self.calls.remove(&call);
                if this_status {
                    self.set_state(command_id, CommandState::CannotTellYet);
                }
            }
            (CallStep::Status, CallAnswer::Unavailable | CallAnswer::Refused(_)) => {
                self.calls.remove(&call);
                if this_status {
                    self.set_state(command_id, CommandState::Unreachable);
                }
            }
            (
                CallStep::Submit | CallStep::Interrupt | CallStep::BodyRange,
                CallAnswer::Unavailable,
            ) => {
                self.calls.remove(&call);
                if this_inline {
                    self.set_state(
                        command_id,
                        CommandState::Unknown {
                            cause: UnknownCause::RouterUnavailable,
                        },
                    );
                }
            }
            (
                CallStep::StageBegin { .. },
                CallAnswer::Staging {
                    stage_id,
                    expires_in,
                },
            ) => {
                self.calls.remove(&call);
                if staging
                    && let Some(next) = self.stages.begun(command_id, stage_id, expires_in, now)
                {
                    self.queue_step(command_id, next);
                }
            }
            (CallStep::StagePiece { .. }, CallAnswer::PieceTaken) => {
                self.calls.remove(&call);
                if staging && let Some(next) = self.stages.piece_taken(command_id) {
                    self.queue_step(command_id, next);
                }
            }
            (CallStep::StageBegin { .. }, CallAnswer::Unavailable)
            | (
                CallStep::StagePiece { .. }
                | CallStep::StageFinalize { .. }
                | CallStep::StageCancel { .. },
                CallAnswer::Refused(_) | CallAnswer::Unavailable,
            ) => {
                self.calls.remove(&call);
                if staging {
                    self.abandon(command_id, UnknownCause::StageAbandoned);
                    self.queue_status_for(command_id);
                }
            }
            _ => return Err(AnswerRefusal::UnexpectedAnswer),
        }
        Ok(effects)
    }

    fn queue_step(&mut self, command_id: CommandId, step: CallStep) {
        if let Some(session) = self
            .commands
            .get(&command_id)
            .map(|record| record.session.clone())
        {
            self.queue.push(QueuedCall {
                command_id,
                session,
                step,
            });
        }
    }
}
