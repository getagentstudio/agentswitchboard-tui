//! V16, pure machines (gw/DEL-05): the gateway's command machine and the
//! stage machine it owns, driven by Hegel through any order of prompts,
//! interrupts, status questions, sends, answers (late ones included),
//! drops, reconnects and the clock, against a scripted Router and an
//! independent oracle (`v16_command_oracle.rs`).
//!
//! It proves, on the machines: each request is sent at most once and the
//! Router never saves one twice, and an unknown never becomes a send (R42);
//! every status answer (on record, not admitted, cannot tell yet,
//! unreachable) lands as R43 says; every call is bounded and a prompt's
//! text comes back at the bound (R44); an interrupt and a status question
//! are never behind a prompt or a piece, and a stop cancels open stages
//! (R49); pieces are at most 16 KiB, in order and complete before finalize,
//! room is refused before it is reserved, and every reservation is released
//! (R50). It does not prove sockets, the daemon, the Router or the TUI (V16
//! `unverified`).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use agentstudio_link_core::command_call_machine::{
    CALL_RECORD_BYTES, COMMAND_RECORD_BYTES, SETTLED_ID_BYTES,
};
use agentstudio_link_core::stage_upload_machine::STAGE_RECORD_BYTES;
use agentstudio_link_core::upward_call_queue::QUEUED_CALL_RECORD_BYTES;
use agentstudio_link_core::{
    AnswerRefusal, CallAnswer, CallStep, CommandAction, CommandCallMachine, CommandEffect,
    CommandId, CommandState, ContentFingerprint, LinkInstant, MAX_LIVE_COMMANDS,
    MAX_SETTLED_HISTORY, StagePhase, StatusAskRefusal, SubmitRefusal, UnknownCause,
};
use agentstudio_link_wire::wire_limits::COMMAND_INLINE_MAX_BYTES;
use agentstudio_link_wire::{CommandPriority, CommandRefusalReason, SessionRef};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::TestCase;
use hegel::generators as gs;
use uuid::Uuid;

use crate::v16_command_oracle::{CommandOracle, RouterWorld, SeenCall};

const V16_REACH: &[&str] = &[
    "R42: a duplicate submit with the same content sent nothing",
    "R42: the same id with other content was refused",
    "R42: a command cut by a drop was asked about, never resent",
    "R43: status answered on record",
    "R43: status answered not admitted",
    "R43: status answered cannot tell yet",
    "R43: status unreachable",
    "R44: a prompt's text came back at the bound",
    "R44: a late receipt settled a command past its bound",
    "R49: an urgent call taken while other calls waited",
    "R49: an interrupt cancelled an open stage",
    "R50: a staged prompt finalized on record",
    "R50: a stage refused for no room",
    "R50: a stage expired and its fate was asked",
    "R50: every stage released once the machine was idle",
];

/// The most a machine at its caps may track: every live command with up to
/// three calls in flight and two queued, its stage, and every ended id.
const TRACKED_BYTES_BOUND: usize = MAX_LIVE_COMMANDS
    * (COMMAND_RECORD_BYTES
        + 3 * CALL_RECORD_BYTES
        + 2 * QUEUED_CALL_RECORD_BYTES
        + STAGE_RECORD_BYTES)
    + MAX_SETTLED_HISTORY * SETTLED_ID_BYTES;

const REFUSALS: [CommandRefusalReason; 3] = [
    CommandRefusalReason::NotAdmitted,
    CommandRefusalReason::BadRequest,
    CommandRefusalReason::NoRoom,
];

fn session(name: &str) -> SessionRef {
    SessionRef {
        session_id: name.to_owned(),
        history: 1,
    }
}

struct CommandDriver {
    machine: CommandCallMachine,
    budget: usize,
    now: LinkInstant,
    world: RouterWorld,
    oracle: CommandOracle,
    fingerprints: Vec<(CommandId, ContentFingerprint)>,
    next_id: u128,
    ever_staged: bool,
    reach: Rc<RefCell<ReachTracker>>,
}

impl CommandDriver {
    /// Marks `label` reached; call only after its deciding assertion.
    fn reached(&self, tc: &TestCase, label: &'static str) {
        tc.event(label);
        self.reach.borrow_mut().mark(label);
    }

    fn drawn_session(tc: &TestCase) -> SessionRef {
        session(if tc.draw(gs::booleans()) { "a" } else { "b" })
    }

    fn drawn_body(tc: &TestCase) -> usize {
        match tc.draw(gs::integers::<u8>().max_value(4)) {
            0 => tc.draw(gs::integers::<usize>().min_value(1).max_value(2_000)),
            1 => COMMAND_INLINE_MAX_BYTES,
            2 | 3 => tc.draw(
                gs::integers::<usize>()
                    .min_value(COMMAND_INLINE_MAX_BYTES + 1)
                    .max_value(COMMAND_INLINE_MAX_BYTES + 3 * 16_384),
            ),
            _ => 2 * 1024 * 1024,
        }
    }

    fn fresh_id(&mut self) -> CommandId {
        self.next_id += 1;
        CommandId(Uuid::from_u128(self.next_id))
    }

    /// Takes the next call, if any, through the oracle's checks.
    fn take_one(&mut self, tc: &TestCase) -> Option<SeenCall> {
        let waiting_before = self.machine.queued_calls();
        let Some(out) = self.machine.next_call(self.now) else {
            assert!(
                !self.machine.is_connected() || waiting_before == 0,
                "a queued call was held back on a live link"
            );
            return None;
        };
        let was_dropped = self.oracle.dropped_unasked.contains(&out.command_id);
        let deadline = self.now.after(Duration::from_secs(10));
        self.oracle
            .observe_call(out.call, out.command_id, &out.step, deadline);
        if out.step.priority() == CommandPriority::Urgent && self.machine.queued_calls() > 0 {
            self.reached(tc, "R49: an urgent call taken while other calls waited");
        }
        if out.step == CallStep::Status && was_dropped {
            self.reached(
                tc,
                "R42: a command cut by a drop was asked about, never resent",
            );
        }
        if out.step.is_stage_step() {
            self.ever_staged = true;
        }
        Some(SeenCall {
            command_id: out.command_id,
            step: out.step,
            deadline,
            timed_out: false,
        })
    }

    /// The scripted Router's answer: the success, or any answer it could
    /// truthfully give.
    fn router_answer(&mut self, tc: &TestCase, seen: &SeenCall, success: bool) -> CallAnswer {
        let command_id = seen.command_id;
        let choice = if success {
            0
        } else {
            tc.draw(gs::integers::<u8>().max_value(3))
        };
        let refused = || CallAnswer::Refused(tc.draw(gs::sampled_from(REFUSALS.to_vec())));
        match &seen.step {
            CallStep::Submit
            | CallStep::Interrupt
            | CallStep::BodyRange
            | CallStep::StageFinalize { .. } => match choice {
                0 => self.world.arrive(command_id).map_or(
                    CallAnswer::Refused(CommandRefusalReason::BadRequest),
                    |receipt| CallAnswer::OnRecord { receipt },
                ),
                1 => refused(),
                _ => {
                    if tc.draw(gs::booleans()) {
                        self.world.arrive(command_id);
                    }
                    CallAnswer::Unavailable
                }
            },
            CallStep::Status => match (self.world.receipt(command_id), choice) {
                (Some(receipt), 0 | 1) => CallAnswer::OnRecord { receipt },
                (None, 0 | 1) => {
                    self.world.retire(command_id);
                    CallAnswer::NotAdmitted
                }
                (_, 2) => CallAnswer::CannotTellYet,
                _ => CallAnswer::Unavailable,
            },
            CallStep::StageBegin { .. } => match choice {
                0 | 1 => CallAnswer::Staging {
                    stage_id: format!("stage-{}", command_id.0.as_u128()),
                    expires_in: Duration::from_secs(
                        tc.draw(gs::integers::<u64>().min_value(1).max_value(400)),
                    ),
                },
                2 => refused(),
                _ => CallAnswer::Unavailable,
            },
            CallStep::StagePiece { .. } => match choice {
                0 | 1 => CallAnswer::PieceTaken,
                2 => refused(),
                _ => CallAnswer::Unavailable,
            },
            CallStep::StageCancel { .. } => match choice {
                0 | 1 => {
                    self.world.cancel(command_id);
                    CallAnswer::StageCancelled
                }
                2 => refused(),
                _ => CallAnswer::Unavailable,
            },
        }
    }

    /// Answers one call the oracle saw, and checks what the machine did.
    fn answer(&mut self, tc: &TestCase, call: agentstudio_link_wire::RequestId, success: bool) {
        let Some(seen) = self.oracle.in_flight.remove(&call) else {
            return;
        };
        let answer = self.router_answer(tc, &seen, success);
        let command_id = seen.command_id;
        match self.machine.on_answer(call, answer.clone(), self.now) {
            Ok(effects) => {
                self.oracle.observe_effects(&effects, &self.world);
                let settled = self.oracle.settled.contains_key(&command_id);
                // No answer of these proves the command's fate: it is unknown.
                let fate_unknown = matches!(
                    (&seen.step, &answer),
                    (
                        CallStep::Submit
                            | CallStep::Interrupt
                            | CallStep::BodyRange
                            | CallStep::StageBegin { .. },
                        CallAnswer::Unavailable,
                    ) | (
                        CallStep::StagePiece { .. }
                            | CallStep::StageFinalize { .. }
                            | CallStep::StageCancel { .. },
                        CallAnswer::Refused(_) | CallAnswer::Unavailable,
                    )
                );
                if fate_unknown && !settled {
                    self.oracle.unknown_ever.insert(command_id);
                }
                if seen.step == CallStep::Status && !settled {
                    let expected = match answer {
                        CallAnswer::CannotTellYet => CommandState::CannotTellYet,
                        _ => CommandState::Unreachable,
                    };
                    assert_eq!(self.machine.state(command_id), Some(expected), "R43");
                    self.reached(
                        tc,
                        match expected {
                            CommandState::CannotTellYet => "R43: status answered cannot tell yet",
                            _ => "R43: status unreachable",
                        },
                    );
                }
                if seen.step == CallStep::Status && settled {
                    self.reached(
                        tc,
                        match answer {
                            CallAnswer::NotAdmitted => "R43: status answered not admitted",
                            _ => "R43: status answered on record",
                        },
                    );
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
            Err(AnswerRefusal::UnknownCall) => assert!(
                self.oracle.settled.contains_key(&command_id),
                "a live command's call was forgotten"
            ),
            Err(AnswerRefusal::UnexpectedAnswer) => panic!("{answer:?} for {:?}", seen.step),
        }
    }
}

#[hegel::state_machine]
impl CommandDriver {
    #[rule]
    fn submit_prompt(&mut self, tc: TestCase) {
        let reuse =
            !self.fingerprints.is_empty() && tc.draw(gs::integers::<u8>().max_value(5)) == 0;
        if reuse {
            let (command_id, fingerprint) = tc.draw(gs::sampled_from(self.fingerprints.clone()));
            let (on, action) = self.oracle.actions[&command_id].clone();
            let same = tc.draw(gs::booleans());
            let offered = if same {
                fingerprint
            } else {
                ContentFingerprint(fingerprint.0 ^ 1)
            };
            let queued = self.machine.queued_calls();
            let result = self.machine.submit(command_id, on, action, offered);
            if self.oracle.settled.contains_key(&command_id) {
                assert_eq!(result, Err(SubmitRefusal::AlreadySettled));
            } else if same {
                assert_eq!(result, Ok(Vec::new()));
                assert_eq!(self.machine.queued_calls(), queued, "nothing more sent");
                self.reached(
                    &tc,
                    "R42: a duplicate submit with the same content sent nothing",
                );
            } else {
                assert_eq!(result, Err(SubmitRefusal::ConflictingContent));
                self.reached(&tc, "R42: the same id with other content was refused");
            }
            return;
        }
        let command_id = self.fresh_id();
        let on = Self::drawn_session(&tc);
        let body_bytes = Self::drawn_body(&tc);
        let fingerprint = ContentFingerprint(tc.draw(gs::integers::<u64>()));
        let room_left = self.budget - self.machine.stages().reserved_bytes();
        let action = CommandAction::Prompt { body_bytes };
        match self
            .machine
            .submit(command_id, on.clone(), action, fingerprint)
        {
            Ok(effects) => {
                assert!(effects.is_empty());
                self.oracle.actions.insert(command_id, (on, action));
                self.fingerprints.push((command_id, fingerprint));
            }
            Err(SubmitRefusal::NoRoom) => {
                assert!(body_bytes > COMMAND_INLINE_MAX_BYTES && body_bytes > room_left);
                assert_eq!(
                    self.budget - self.machine.stages().reserved_bytes(),
                    room_left
                );
                self.reached(&tc, "R50: a stage refused for no room");
            }
            Err(SubmitRefusal::TooManyCommands) => {
                assert_eq!(self.machine.live_commands(), MAX_LIVE_COMMANDS);
            }
            Err(SubmitRefusal::TooManyStages) => assert!(body_bytes > COMMAND_INLINE_MAX_BYTES),
            Err(other) => panic!("a fresh prompt refused: {other:?}"),
        }
    }

    #[rule]
    fn submit_interrupt(&mut self, tc: TestCase) {
        let command_id = self.fresh_id();
        let on = Self::drawn_session(&tc);
        let open_before: Vec<CommandId> = self
            .machine
            .stages()
            .stages_of(&on)
            .into_iter()
            .filter(|staged| {
                matches!(
                    self.machine.stages().phase(*staged),
                    Some(StagePhase::Open { .. })
                )
            })
            .collect();
        let Ok(effects) = self.machine.submit(
            command_id,
            on.clone(),
            CommandAction::Interrupt,
            ContentFingerprint(0),
        ) else {
            assert_eq!(self.machine.live_commands(), MAX_LIVE_COMMANDS);
            return;
        };
        assert_eq!(
            effects.first(),
            Some(&CommandEffect::CancelOpenStages {
                session: on.clone()
            })
        );
        self.oracle
            .actions
            .insert(command_id, (on.clone(), CommandAction::Interrupt));
        self.oracle.urgent_waiting.insert(command_id);
        self.oracle.stop_reaches(&on);
        self.oracle.observe_effects(&effects, &self.world);
        for staged in &open_before {
            assert!(matches!(
                self.machine.stages().phase(*staged),
                Some(StagePhase::Cancelling { .. })
            ));
        }
        if !open_before.is_empty() {
            self.reached(&tc, "R49: an interrupt cancelled an open stage");
        }
    }

    #[rule]
    fn ask_status(&mut self, tc: TestCase) {
        let live: Vec<CommandId> = self
            .oracle
            .actions
            .keys()
            .filter(|command_id| !self.oracle.settled.contains_key(command_id))
            .copied()
            .collect();
        tc.assume(!live.is_empty());
        let command_id = tc.draw(gs::sampled_from(live));
        match self.machine.ask_status(command_id) {
            Ok(()) => {
                self.oracle.urgent_waiting.insert(command_id);
            }
            Err(StatusAskRefusal::NotUnknown) => {}
            Err(StatusAskRefusal::UnknownCommand) => panic!("a live command is unknown"),
        }
    }

    #[rule]
    fn take_call(&mut self, tc: TestCase) {
        self.take_one(&tc);
    }

    #[rule]
    fn answer_call(&mut self, tc: TestCase) {
        let calls: Vec<_> = self.oracle.in_flight.keys().copied().collect();
        tc.assume(!calls.is_empty());
        let call = tc.draw(gs::sampled_from(calls));
        self.answer(&tc, call, false);
    }

    /// An upload that goes well: take and answer the next calls with the
    /// Router's success, so a staged prompt can reach its finalize.
    #[rule]
    fn pump_successes(&mut self, tc: TestCase) {
        let rounds = tc.draw(gs::integers::<usize>().min_value(1).max_value(40));
        for _ in 0..rounds {
            if self.take_one(&tc).is_none() {
                break;
            }
            let newest = self.oracle.in_flight.keys().next_back().copied();
            if let Some(call) = newest {
                self.answer(&tc, call, true);
            }
        }
    }

    #[rule]
    fn advance_clock(&mut self, tc: TestCase) {
        let step = tc.draw(gs::sampled_from(vec![1u64, 2_000, 10_000, 60_000, 300_000]));
        self.now = LinkInstant::from_millis(self.now.as_millis() + step);
        let open_before: Vec<CommandId> = self
            .oracle
            .actions
            .keys()
            .filter(|command_id| {
                matches!(
                    self.machine.stages().phase(**command_id),
                    Some(StagePhase::Open { .. })
                )
            })
            .copied()
            .collect();
        let status_in_flight: Vec<CommandId> = self
            .oracle
            .in_flight
            .values()
            .filter(|seen| seen.step == CallStep::Status && self.now.has_reached(seen.deadline))
            .map(|seen| seen.command_id)
            .collect();
        self.oracle.observe_clock(self.now);
        let effects = self.machine.tick(self.now);
        self.oracle.observe_effects(&effects, &self.world);
        self.oracle.assert_text_due_came_back(self.now);
        if effects
            .iter()
            .any(|effect| matches!(effect, CommandEffect::ReturnTextToComposer { .. }))
        {
            self.reached(&tc, "R44: a prompt's text came back at the bound");
        }
        for command_id in status_in_flight {
            if !self.oracle.settled.contains_key(&command_id) {
                assert_eq!(
                    self.machine.state(command_id),
                    Some(CommandState::Unreachable)
                );
                self.reached(&tc, "R43: status unreachable");
            }
        }
        for command_id in open_before {
            if self.machine.stages().phase(command_id).is_none()
                && self.machine.state(command_id)
                    == Some(CommandState::Unknown {
                        cause: UnknownCause::StageAbandoned,
                    })
            {
                self.oracle.unknown_ever.insert(command_id);
                self.reached(&tc, "R50: a stage expired and its fate was asked");
            }
        }
    }

    #[rule]
    fn drop_link(&mut self, tc: TestCase) {
        tc.assume(self.machine.is_connected());
        let carried: Vec<SeenCall> = self.oracle.in_flight.values().cloned().collect();
        for seen in carried {
            let saves = matches!(
                seen.step,
                CallStep::Submit
                    | CallStep::Interrupt
                    | CallStep::BodyRange
                    | CallStep::StageFinalize { .. }
            );
            if saves && tc.draw(gs::booleans()) {
                self.world.arrive(seen.command_id);
            }
        }
        self.oracle.observe_drop();
        self.machine.connection_lost();
    }

    #[rule]
    fn reconnect(&mut self, tc: TestCase) {
        tc.assume(!self.machine.is_connected());
        self.machine.connection_up();
        self.oracle.observe_reconnect();
    }

    #[invariant(always_run)]
    fn sent_once_bounded_and_released(&self, tc: TestCase) {
        assert!(
            self.world.most_admissions() <= 1,
            "the Router saved a request twice"
        );
        assert!(self.machine.stages().reserved_bytes() <= self.budget);
        assert!(self.machine.tracked_bytes() <= TRACKED_BYTES_BOUND);
        for command_id in self.oracle.settled.keys() {
            assert_eq!(self.machine.state(*command_id), None);
            assert_eq!(
                self.machine.stages().phase(*command_id),
                None,
                "stage kept after its end"
            );
        }
        for command_id in &self.oracle.unknown_ever {
            assert_eq!(
                self.machine.stages().phase(*command_id),
                None,
                "unknown kept its stage"
            );
        }
        if self.machine.live_commands() == 0 {
            assert_eq!(self.machine.stages().reserved_bytes(), 0);
            assert!(self.machine.stages().is_empty());
            assert_eq!(self.machine.queued_calls(), 0);
            assert_eq!(self.machine.calls_in_flight(), 0);
            if self.ever_staged {
                self.reached(&tc, "R50: every stage released once the machine was idle");
            }
        }
    }
}

#[test]
fn v16_commands_are_sent_once_answered_honestly_and_bounded() {
    let reach = Rc::new(RefCell::new(ReachTracker::new(V16_REACH)));
    hegel::Hegel::new(|tc| {
        let budget = tc.draw(
            gs::integers::<usize>()
                .min_value(COMMAND_INLINE_MAX_BYTES + 1)
                .max_value(3 * 1024 * 1024),
        );
        let mut machine = CommandCallMachine::new(budget);
        machine.connection_up();
        let driver = CommandDriver {
            machine,
            budget,
            now: LinkInstant::from_millis(0),
            world: RouterWorld::default(),
            oracle: CommandOracle::default(),
            fingerprints: Vec::new(),
            next_id: 0,
            ever_staged: false,
            reach: Rc::clone(&reach),
        };
        hegel::stateful::machine(driver).steps(100).run(tc);
    })
    .settings(campaign_settings("v16 commands", 400))
    .run();
    let reach = reach.borrow();
    println!("v16 commands reach: {reach:?}");
    reach.assert_all_reached();
}
