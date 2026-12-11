//! How the V16 driver answers one call and checks what the machine did with
//! it: the scripted Router's answer, the oracle's settlement and text
//! checks, the R43 state a status answer leaves, and the reach labels each
//! deciding check earns. A child of `v16_commands`.

use agentstudio_link_core::{
    AnswerRefusal, CallAnswer, CallStep, CommandState, RouterCommandState,
};
use hegel::TestCase;

use super::CommandDriver;

impl CommandDriver {
    /// Answers one call the oracle saw, and checks what the machine did.
    pub(super) fn answer(
        &mut self,
        tc: &TestCase,
        call: agentstudio_link_wire::RequestId,
        success: bool,
    ) {
        let Some(seen) = self.oracle.in_flight.remove(&call) else {
            return;
        };
        let answer = self.world.answer(tc, &seen, success);
        let command_id = seen.command_id;
        let text_back_before = self.oracle.text_returned.contains(&command_id);
        let state_before = self.machine.state(command_id);
        // A status question for this command asked after this one (a higher
        // call number) is still kept on the link: this is the earlier
        // question's answer. An older question still pending does not count.
        let newer_asked = seen.step == CallStep::Status
            && self.oracle.in_flight.iter().any(|(other_call, other)| {
                *other_call > call
                    && other.command_id == command_id
                    && matches!(other.step, CallStep::Status)
            });
        let effects = match self.machine.on_answer(call, answer.clone(), self.now) {
            Ok(effects) => effects,
            Err(AnswerRefusal::UnknownCall) => {
                // No call of a live command is ever dropped (R43): only an
                // ended command's call is unknown.
                assert!(
                    self.oracle.settled.contains_key(&command_id),
                    "a live command's call was forgotten: {:?}",
                    seen.step
                );
                return;
            }
            Err(AnswerRefusal::UnexpectedAnswer) => panic!("{answer:?} for {:?}", seen.step),
        };
        self.oracle
            .check_answer_effects(&seen, &answer, &effects, text_back_before);
        self.oracle.observe_effects(&effects, &self.world);
        self.oracle.observe_answer(&seen, &answer, self.now);
        let settled = self.oracle.settled.contains_key(&command_id);
        let live = !seen.timed_out;
        if seen.step == CallStep::Status && !settled {
            // A live question's answer sets the state (R43); a late one that
            // settles nothing leaves it as it was.
            let expected = match (&answer, live) {
                (CallAnswer::CannotTellYet, true) => Some(CommandState::CannotTellYet),
                (_, true) => Some(CommandState::Unreachable),
                (_, false) => state_before,
            };
            assert_eq!(self.machine.state(command_id), expected, "R43");
            if live {
                self.reached(
                    tc,
                    match answer {
                        CallAnswer::CannotTellYet => "R43: status answered cannot tell yet",
                        _ => "R43: status unreachable",
                    },
                );
            }
        }
        if seen.step == CallStep::Status && settled {
            self.reached(
                tc,
                match answer {
                    CallAnswer::NotAdmitted => "R43: status answered not admitted",
                    _ => "R43: status answered on record",
                },
            );
            if seen.timed_out {
                self.reached(
                    tc,
                    "R43: a late status answer settled a command past its bound",
                );
            }
            if newer_asked {
                self.reached(
                    tc,
                    "R43: an earlier question's answer settled after a newer one was asked",
                );
            }
        }
        if let CallAnswer::OnRecord { state, .. } = &answer
            && settled
            && self.oracle.is_prompt(command_id)
            && !text_back_before
        {
            // check_answer_effects decided the text for this receipt state.
            if matches!(state, RouterCommandState::Refused { .. }) {
                self.reached(
                    tc,
                    "R43: a recorded refusal on record gave the prompt's text back",
                );
            } else if matches!(
                state,
                RouterCommandState::Queued | RouterCommandState::Ended
            ) {
                self.reached(tc, "R43: a queued or ended receipt kept the prompt's text");
            } else if matches!(state, RouterCommandState::PulledBack) {
                self.reached(tc, "R43: a pulled-back receipt gave the prompt's text back");
            } else if matches!(state, RouterCommandState::Expired) {
                self.reached(tc, "R43: an expired receipt gave the prompt's text back");
            } else if matches!(state, RouterCommandState::Cancelled) {
                self.reached(tc, "R43: a deleted entry's receipt kept the prompt's text");
            }
        }
        if seen.timed_out && settled && matches!(answer, CallAnswer::OnRecord { .. }) {
            self.reached(tc, "R44: a late receipt settled a command past its bound");
        }
        if matches!(seen.step, CallStep::StageFinalize { .. })
            && matches!(answer, CallAnswer::OnRecord { .. })
            && settled
        {
            self.reached(tc, "R50: a staged prompt finalized on record");
        }
    }
}
