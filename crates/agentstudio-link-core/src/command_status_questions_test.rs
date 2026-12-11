//! Pinned status-question cases (R42, R43): a question past its bound or
//! past a newer one still settles the command, the per-command cap refuses
//! rather than evicts, an inconclusive answer concludes nothing, and a
//! command never taken here is only ever asked about.

use agentstudio_link_wire::{EventNumber, SessionRef};

use super::super::command_call_machine_test::{
    at, command, connected, on_record, prompt, session, submit,
};
use crate::command_call_machine::MAX_STATUS_CALLS_PER_COMMAND;
use crate::command_call_types::{
    AnswerRefusal, CallAnswer, CallStep, CommandEffect, CommandSettlement, CommandState,
    RouterCommandState, StatusAskRefusal,
};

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

/// R42, R43: a command the machine never took is asked about once its fate is asked, and only
/// asked: its one call is the status question, and the answer settles it.
#[test]
fn a_command_never_taken_here_is_only_asked_about_and_its_answer_settles_it() {
    let mut machine = connected();
    let on: SessionRef = session();

    machine.ask_status_of(command(7), on.clone()).unwrap();
    let asked = machine.next_call(at(0)).unwrap();
    let again = machine.ask_status_of(command(7), on.clone());
    let effects = machine
        .on_answer(
            asked.call,
            on_record(EventNumber(42), RouterCommandState::FailedBeforeEffect),
            at(1),
        )
        .unwrap();

    assert_eq!(asked.step, CallStep::Status);
    assert_eq!(asked.command_id, command(7));
    assert_eq!(again, Err(StatusAskRefusal::NotUnknown), "already asking");
    assert!(machine.next_call(at(1)).is_none(), "nothing else goes up");
    assert_eq!(
        effects,
        vec![CommandEffect::Settled {
            command_id: command(7),
            settlement: CommandSettlement::OnRecord {
                receipt: EventNumber(42),
                state: RouterCommandState::FailedBeforeEffect,
            },
        }],
        "no text comes back for a command whose text is not held, even one proven without effect"
    );
    assert_eq!(
        machine.ask_status_of(command(7), on),
        Err(StatusAskRefusal::NotUnknown),
        "it ended here"
    );
}

/// Review R2 B4 (R43, R44): a status answer that a prompt's waiting entry was deleted, pulled
/// back or expired is a receipt on record and settles it, never leaving it unreachable; the
/// text comes back for a pulled-back or expired entry, never for one the person deleted.
#[test]
fn a_cancelled_pulled_back_or_expired_entry_on_record_settles_with_its_text_rule() {
    let cases = [
        (RouterCommandState::Cancelled, false),
        (RouterCommandState::PulledBack, true),
        (RouterCommandState::Expired, true),
    ];
    for (n, (state, text_back)) in (1u128..).zip(cases) {
        let mut machine = connected();
        submit(&mut machine, n, prompt(10));
        machine.next_call(at(0)).unwrap();
        machine.connection_lost();
        machine.connection_up();
        let asked = machine.next_call(at(1)).unwrap();

        let effects = machine
            .on_answer(asked.call, on_record(EventNumber(7), state.clone()), at(2))
            .unwrap();

        assert_eq!(asked.step, CallStep::Status, "{state:?}");
        let mut expected = Vec::new();
        if text_back {
            expected.push(CommandEffect::ReturnTextToComposer {
                command_id: command(n),
            });
        }
        expected.push(CommandEffect::Settled {
            command_id: command(n),
            settlement: CommandSettlement::OnRecord {
                receipt: EventNumber(7),
                state: state.clone(),
            },
        });
        assert_eq!(effects, expected, "{state:?}");
        assert_eq!(machine.state(command(n)), None, "{state:?} settled it");
    }
}
