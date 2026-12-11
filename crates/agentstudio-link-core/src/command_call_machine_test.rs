//! Pinned command-machine cases, one per rule the generated V16 campaign
//! (`tests/integration/v16_commands.rs`) also drives.

use std::time::Duration;

use agentstudio_link_wire::wire_limits::COMMAND_INLINE_MAX_BYTES;
use agentstudio_link_wire::{CommandRefusalReason, EventNumber};
use uuid::Uuid;

use super::*;
use crate::command_call_types::{AnswerRefusal, CallAnswer, RouterCommandState};
use crate::stage_upload_machine::StagePhase;

fn on_record(receipt: EventNumber, state: RouterCommandState) -> CallAnswer {
    CallAnswer::OnRecord { receipt, state }
}

const MIB: usize = 1024 * 1024;

fn command(n: u128) -> CommandId {
    CommandId(Uuid::from_u128(n))
}

fn session() -> SessionRef {
    SessionRef {
        session_id: "a".to_owned(),
        history: 1,
    }
}

fn at(millis: u64) -> LinkInstant {
    LinkInstant::from_millis(millis)
}

fn prompt(body_bytes: usize) -> CommandAction {
    CommandAction::Prompt { body_bytes }
}

fn connected() -> CommandCallMachine {
    let mut machine = CommandCallMachine::new(64 * MIB);
    machine.connection_up();
    machine
}

fn submit(machine: &mut CommandCallMachine, n: u128, action: CommandAction) -> Vec<CommandEffect> {
    machine
        .submit(
            command(n),
            session(),
            action,
            ContentFingerprint(u64::try_from(n).unwrap()),
        )
        .unwrap()
}

/// Opens a staged prompt and answers begin; returns its first piece's call.
fn staged(machine: &mut CommandCallMachine, n: u128, body_bytes: usize) -> OutboundCall {
    submit(machine, n, prompt(body_bytes));
    let begin = machine.next_call(at(0)).unwrap();
    assert!(matches!(begin.step, CallStep::StageBegin { .. }));
    let staging = CallAnswer::Staging {
        stage_id: "stage-1".to_owned(),
        expires_in: Duration::from_secs(60),
    };
    machine.on_answer(begin.call, staging, at(1)).unwrap();
    machine.next_call(at(2)).unwrap()
}

#[test]
fn a_dropped_link_never_resends_and_the_next_connection_asks_what_happened() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    let sent = machine.next_call(at(0)).unwrap();
    assert_eq!(sent.step, CallStep::Submit);
    machine.connection_lost();
    assert_eq!(
        machine.state(command(1)),
        Some(CommandState::Unknown {
            cause: UnknownCause::LinkDropped
        })
    );
    assert_eq!(machine.next_call(at(1)), None, "nothing leaves while down");
    machine.connection_up();
    let asked = machine.next_call(at(2)).unwrap();
    assert_eq!(asked.step, CallStep::Status, "a question, never a resend");
    assert_eq!(machine.next_call(at(3)), None);
    let effects = machine
        .on_answer(asked.call, CallAnswer::NotAdmitted, at(4))
        .unwrap();
    assert_eq!(
        effects,
        vec![
            CommandEffect::ReturnTextToComposer {
                command_id: command(1)
            },
            CommandEffect::Settled {
                command_id: command(1),
                settlement: CommandSettlement::NotAdmitted
            },
        ]
    );
    assert_eq!(
        machine.submit(command(1), session(), prompt(10), ContentFingerprint(1)),
        Err(SubmitRefusal::AlreadySettled)
    );
}

#[test]
fn an_unanswered_call_at_the_bound_gives_the_text_back_and_a_late_receipt_still_settles() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    let sent = machine.next_call(at(0)).unwrap();
    assert!(machine.tick(at(9_999)).is_empty());
    assert_eq!(
        machine.tick(at(10_000)),
        vec![CommandEffect::ReturnTextToComposer {
            command_id: command(1)
        }]
    );
    assert_eq!(
        machine.state(command(1)),
        Some(CommandState::Unknown {
            cause: UnknownCause::CallBoundPassed
        })
    );
    assert!(
        machine.tick(at(20_000)).is_empty(),
        "the text goes back once"
    );
    let receipt = EventNumber(41);
    assert_eq!(
        machine
            .on_answer(
                sent.call,
                on_record(receipt, RouterCommandState::Queued),
                at(20_001)
            )
            .unwrap(),
        vec![CommandEffect::Settled {
            command_id: command(1),
            settlement: CommandSettlement::OnRecord {
                receipt,
                state: RouterCommandState::Queued
            }
        }]
    );
}

/// Reviewer finding F1 (d450497): a status question past its bound left the
/// command unreachable, and its later definitive answer was discarded.
#[test]
fn a_late_status_answer_past_its_bound_still_settles_the_command() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    machine.next_call(at(0)).unwrap();
    machine.tick(at(10_000));
    machine.ask_status(command(1)).unwrap();
    let asked = machine.next_call(at(10_001)).unwrap();
    assert_eq!(asked.step, CallStep::Status);
    machine.tick(at(20_001));
    assert_eq!(machine.state(command(1)), Some(CommandState::Unreachable));
    let receipt = EventNumber(41);
    assert_eq!(
        machine
            .on_answer(
                asked.call,
                on_record(receipt, RouterCommandState::Placed),
                at(20_002)
            )
            .unwrap(),
        vec![CommandEffect::Settled {
            command_id: command(1),
            settlement: CommandSettlement::OnRecord {
                receipt,
                state: RouterCommandState::Placed
            }
        }]
    );
    assert_eq!(machine.state(command(1)), None);
    assert_eq!(machine.calls_in_flight(), 0, "nothing of it is kept");
}

/// Reviewer finding F4 (a603669): asking again must not throw away the
/// earlier question; its late definitive answer still settles the command,
/// and the newer question's later "cannot tell yet" changes nothing.
#[test]
fn an_earlier_status_questions_late_answer_settles_after_a_newer_question_was_sent() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    machine.next_call(at(0)).unwrap();
    machine.tick(at(10_000));
    machine.ask_status(command(1)).unwrap();
    let first = machine.next_call(at(10_001)).unwrap();
    machine.tick(at(20_001));
    machine.ask_status(command(1)).unwrap();
    let second = machine.next_call(at(20_002)).unwrap();
    assert_eq!(second.step, CallStep::Status);
    let receipt = EventNumber(41);
    assert_eq!(
        machine
            .on_answer(
                first.call,
                on_record(receipt, RouterCommandState::Placed),
                at(20_003)
            )
            .unwrap(),
        vec![CommandEffect::Settled {
            command_id: command(1),
            settlement: CommandSettlement::OnRecord {
                receipt,
                state: RouterCommandState::Placed
            }
        }]
    );
    assert_eq!(
        machine.on_answer(second.call, CallAnswer::CannotTellYet, at(20_004)),
        Err(AnswerRefusal::UnknownCall),
        "the command already ended"
    );
    assert_eq!(machine.state(command(1)), None);
    assert_eq!(machine.calls_in_flight(), 0);
}

/// Reviewer review R4 (13e610d): a command holds at most
/// `MAX_STATUS_CALLS_PER_COMMAND` status questions, and the cap is kept by
/// refusing a further question, never by dropping one already sent: the
/// first question's late definitive answer still settles the command.
#[test]
fn asking_past_the_status_cap_refuses_without_evicting_earlier_questions() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    machine.next_call(at(0)).unwrap();
    let mut now = 10_000;
    machine.tick(at(now));
    let mut asked = Vec::new();
    for _ in 0..MAX_STATUS_CALLS_PER_COMMAND {
        machine.ask_status(command(1)).unwrap();
        asked.push(machine.next_call(at(now + 1)).unwrap());
        now += 10_001;
        machine.tick(at(now));
    }
    assert_eq!(
        machine.ask_status(command(1)),
        Err(StatusAskRefusal::TooManyStatusQuestions)
    );
    assert_eq!(machine.next_call(at(now)), None, "no fifth question queued");
    // The late inline call plus every status question sent, all kept.
    assert_eq!(machine.calls_in_flight(), 1 + MAX_STATUS_CALLS_PER_COMMAND);
    let receipt = EventNumber(41);
    assert_eq!(
        machine
            .on_answer(
                asked[0].call,
                on_record(receipt, RouterCommandState::Placed),
                at(now + 1)
            )
            .unwrap(),
        vec![CommandEffect::Settled {
            command_id: command(1),
            settlement: CommandSettlement::OnRecord {
                receipt,
                state: RouterCommandState::Placed
            }
        }]
    );
    assert_eq!(machine.calls_in_flight(), 0);
}

/// Reviewer finding F2 (d450497): a receipt keeps the Router's state, and a
/// recorded refusal or a failure before any effect gives the text back
/// while a queued, placed or ended receipt does not (R43, R44, R62).
#[test]
fn a_receipt_keeps_its_router_state_and_only_a_no_effect_state_gives_the_text_back() {
    let refused = RouterCommandState::Refused {
        reason: "the agent cannot take text mid-turn".to_owned(),
    };
    let cases = [
        (RouterCommandState::Queued, false),
        (RouterCommandState::Ended, false),
        (RouterCommandState::MayHaveHappened, false),
        (refused, true),
        (RouterCommandState::FailedBeforeEffect, true),
    ];
    for (n, (state, text_back)) in (1u128..).zip(cases) {
        let mut machine = connected();
        submit(&mut machine, n, prompt(10));
        let sent = machine.next_call(at(0)).unwrap();
        let receipt = EventNumber(7);
        let effects = machine
            .on_answer(sent.call, on_record(receipt, state.clone()), at(1))
            .unwrap();
        let mut expected = Vec::new();
        if text_back {
            expected.push(CommandEffect::ReturnTextToComposer {
                command_id: command(n),
            });
        }
        expected.push(CommandEffect::Settled {
            command_id: command(n),
            settlement: CommandSettlement::OnRecord { receipt, state },
        });
        assert_eq!(effects, expected);
    }
}

#[test]
fn an_interrupt_goes_ahead_of_queued_prompts_and_pieces() {
    let mut machine = connected();
    let first_piece = staged(&mut machine, 1, COMMAND_INLINE_MAX_BYTES + 1);
    machine
        .on_answer(first_piece.call, CallAnswer::PieceTaken, at(3))
        .unwrap();
    submit(&mut machine, 2, prompt(10));
    submit(&mut machine, 3, CommandAction::Interrupt);
    assert_eq!(machine.next_call(at(4)).unwrap().step, CallStep::Interrupt);
}

#[test]
fn an_interrupt_cancels_the_sessions_open_stage_and_its_text_comes_back() {
    let mut machine = connected();
    let piece = staged(&mut machine, 1, 2 * MIB);
    assert!(machine.stages().reserved_bytes() > 0);
    let effects = submit(&mut machine, 2, CommandAction::Interrupt);
    assert_eq!(
        effects,
        vec![CommandEffect::CancelOpenStages { session: session() }]
    );
    assert_eq!(machine.stages().reserved_bytes(), 0, "released at once");
    assert_eq!(machine.next_call(at(3)).unwrap().step, CallStep::Interrupt);
    // The piece on the link is answered; no more pieces follow it.
    machine
        .on_answer(piece.call, CallAnswer::PieceTaken, at(4))
        .unwrap();
    let cancel = machine.next_call(at(5)).unwrap();
    assert_eq!(
        cancel.step,
        CallStep::StageCancel {
            stage_id: "stage-1".to_owned()
        }
    );
    assert_eq!(machine.next_call(at(6)), None);
    assert_eq!(
        machine
            .on_answer(cancel.call, CallAnswer::StageCancelled, at(7))
            .unwrap(),
        vec![
            CommandEffect::ReturnTextToComposer {
                command_id: command(1)
            },
            CommandEffect::Settled {
                command_id: command(1),
                settlement: CommandSettlement::Cancelled
            },
        ]
    );
}

/// The V16 campaign's first red (seed 1592590339): a stop after the last
/// piece, with finalize queued and not sent, let finalize go up.
#[test]
fn a_stop_with_finalize_queued_but_not_sent_cancels_the_stage_instead() {
    let mut machine = connected();
    let mut call = staged(&mut machine, 1, COMMAND_INLINE_MAX_BYTES + 1);
    loop {
        machine
            .on_answer(call.call, CallAnswer::PieceTaken, at(3))
            .unwrap();
        if matches!(
            machine.stages().phase(command(1)),
            Some(StagePhase::Finalizing { .. })
        ) {
            break; // the last piece was taken; finalize is queued, not sent
        }
        call = machine.next_call(at(3)).unwrap();
    }
    submit(&mut machine, 2, CommandAction::Interrupt);
    let taken: Vec<CallStep> = std::iter::from_fn(|| machine.next_call(at(4)))
        .map(|out| out.step)
        .collect();
    assert_eq!(
        taken,
        vec![
            CallStep::Interrupt,
            CallStep::StageCancel {
                stage_id: "stage-1".to_owned()
            }
        ],
        "no finalize after a stop while it was still queued"
    );
}

/// Verifier finding F1 (2922dac): a stage whose last piece was taken, with
/// finalize queued and not sent, lost its expiry (A36) and kept its room.
#[test]
fn a_stage_expiring_with_finalize_queued_is_abandoned_and_asked_about() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(COMMAND_INLINE_MAX_BYTES + 1));
    let begin = machine.next_call(at(0)).unwrap();
    let staging = CallAnswer::Staging {
        stage_id: "stage-1".to_owned(),
        expires_in: Duration::from_secs(1),
    };
    machine.on_answer(begin.call, staging, at(0)).unwrap();
    loop {
        let piece = machine.next_call(at(10)).unwrap();
        assert!(matches!(piece.step, CallStep::StagePiece { .. }));
        machine
            .on_answer(piece.call, CallAnswer::PieceTaken, at(20))
            .unwrap();
        if matches!(
            machine.stages().phase(command(1)),
            Some(StagePhase::Finalizing { .. })
        ) {
            break; // every piece taken; finalize is queued, not sent
        }
    }
    assert!(machine.tick(at(999)).is_empty());
    assert!(
        machine.stages().reserved_bytes() > 0,
        "still staging before expiry"
    );
    machine.tick(at(1_000));
    assert_eq!(
        machine.stages().reserved_bytes(),
        0,
        "room released at expiry"
    );
    assert_eq!(machine.stages().phase(command(1)), None);
    assert_eq!(
        machine.state(command(1)),
        Some(CommandState::Unknown {
            cause: UnknownCause::StageAbandoned
        })
    );
    let taken: Vec<CallStep> = std::iter::from_fn(|| machine.next_call(at(1_001)))
        .map(|out| out.step)
        .collect();
    assert_eq!(
        taken,
        vec![CallStep::Status],
        "no stale finalize: the expired stage's fate is asked"
    );
}

#[test]
fn the_same_id_with_other_content_is_refused_and_with_the_same_content_sends_nothing() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    assert_eq!(
        machine.submit(command(1), session(), prompt(11), ContentFingerprint(1)),
        Err(SubmitRefusal::ConflictingContent)
    );
    assert_eq!(
        machine.submit(command(1), session(), prompt(10), ContentFingerprint(1)),
        Ok(Vec::new())
    );
    assert!(machine.next_call(at(0)).is_some());
    assert_eq!(machine.next_call(at(1)), None, "sent once");
}

#[test]
fn the_status_question_answers_cannot_tell_yet_and_unreachable_without_concluding() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    machine.next_call(at(0)).unwrap();
    machine.tick(at(10_000));
    machine.ask_status(command(1)).unwrap();
    let asked = machine.next_call(at(10_001)).unwrap();
    machine
        .on_answer(asked.call, CallAnswer::CannotTellYet, at(10_002))
        .unwrap();
    assert_eq!(machine.state(command(1)), Some(CommandState::CannotTellYet));
    machine.ask_status(command(1)).unwrap();
    machine.next_call(at(10_003)).unwrap();
    machine.tick(at(20_003));
    assert_eq!(machine.state(command(1)), Some(CommandState::Unreachable));
    assert_eq!(machine.queued_calls(), 0, "nothing is resent by itself");
}

#[test]
fn a_refusal_before_the_router_settles_and_gives_the_text_back() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    let sent = machine.next_call(at(0)).unwrap();
    let refused = CallAnswer::Refused(CommandRefusalReason::NotAdmitted);
    assert_eq!(
        machine.on_answer(sent.call, refused, at(1)).unwrap(),
        vec![
            CommandEffect::ReturnTextToComposer {
                command_id: command(1)
            },
            CommandEffect::Settled {
                command_id: command(1),
                settlement: CommandSettlement::Refused(CommandRefusalReason::NotAdmitted)
            },
        ]
    );
    assert_eq!(machine.live_commands(), 0);
    assert_eq!(machine.calls_in_flight(), 0);
}

#[test]
fn an_answer_that_does_not_fit_its_step_changes_nothing() {
    let mut machine = connected();
    submit(&mut machine, 1, prompt(10));
    let sent = machine.next_call(at(0)).unwrap();
    assert_eq!(
        machine.on_answer(sent.call, CallAnswer::PieceTaken, at(1)),
        Err(AnswerRefusal::UnexpectedAnswer)
    );
    assert!(matches!(
        machine.state(command(1)),
        Some(CommandState::InFlight { .. })
    ));
    assert_eq!(
        machine.on_answer(RequestId(999), CallAnswer::PieceTaken, at(1)),
        Err(AnswerRefusal::UnknownCall)
    );
}
