use super::*;

const HISTORY: u64 = 4;

fn at(millis: u64) -> LinkInstant {
    LinkInstant::from_millis(millis)
}

fn yes(through: u64) -> WitnessAnswer {
    WitnessAnswer {
        through: EventNumber(through),
        history: HISTORY,
        coverage: Coverage::Known,
        verdict: WitnessVerdict::Yes,
    }
}

fn live_through_12() -> FollowMachine {
    let (mut machine, _) = FollowMachine::after_baseline(HISTORY, EventNumber(10), at(0));
    assert_eq!(
        machine.on_event(EventNumber(11), 1),
        FollowEffect::HandOn(EventNumber(11))
    );
    assert_eq!(
        machine.on_event(EventNumber(12), 2),
        FollowEffect::HandOn(EventNumber(12))
    );
    machine
}

#[test]
fn a_router_cut_off_with_every_report_witnessed_is_certified_continuation() {
    let mut machine = live_through_12();
    machine.on_witness(yes(12));
    assert_eq!(
        machine.on_follow_end(FollowEnd::Continue, at(100)),
        FollowEffect::OpenAttempt(FollowStart::After {
            position: EventNumber(12)
        })
    );
}

#[test]
fn unknown_coverage_at_a_matching_history_rebases_instead_of_resuming() {
    let mut machine = live_through_12();
    machine.on_witness(yes(12));
    machine.on_witness(WitnessAnswer {
        coverage: Coverage::Unknown,
        ..yes(12)
    });
    assert_eq!(
        machine.on_follow_end(FollowEnd::Continue, at(100)),
        FollowEffect::NeedBaseline
    );
}

#[test]
fn handed_on_but_unwitnessed_events_never_become_the_position() {
    let mut machine = live_through_12();
    machine.on_witness(yes(11));
    assert_eq!(machine.witnessed(), EventNumber(11));
    assert_eq!(
        machine.on_follow_end(FollowEnd::Continue, at(100)),
        FollowEffect::NeedBaseline,
        "event 12 was handed on but not witnessed"
    );
}

#[test]
fn a_reconnect_always_takes_a_new_witnessed_baseline() {
    let mut machine = live_through_12();
    machine.on_witness(yes(12));
    machine.on_link_lost();
    assert_eq!(machine.on_connected(), FollowEffect::NeedBaseline);
    assert_eq!(
        machine.on_baseline_witnessed(HISTORY, EventNumber(20), at(200)),
        FollowEffect::OpenAttempt(FollowStart::After {
            position: EventNumber(20)
        })
    );
}

#[test]
fn a_gap_in_the_frame_count_rereads_after_the_last_handed_and_never_repeats() {
    let mut machine = live_through_12();
    assert_eq!(
        machine.on_event(EventNumber(14), 4),
        FollowEffect::RereadStretch {
            after: EventNumber(12)
        }
    );
    assert_eq!(machine.on_reread_open(at(50)), FollowEffect::Accepted);
    assert_eq!(machine.on_event(EventNumber(12), 1), FollowEffect::Dropped);
    assert_eq!(
        machine.on_event(EventNumber(13), 2),
        FollowEffect::HandOn(EventNumber(13))
    );
}

#[test]
fn an_opening_with_no_first_frame_goes_silent_then_fails_at_its_total_limit() {
    let (mut machine, _) = FollowMachine::after_baseline(HISTORY, EventNumber(1), at(0));
    assert_eq!(
        machine.on_tick(at(5_000)),
        Some(FollowEffect::AttemptSilent)
    );
    assert_eq!(
        machine.on_tick(at(30_000)),
        Some(FollowEffect::Ended(FollowTerminal::OpeningFailed))
    );
}

#[test]
fn an_attempt_heard_from_with_no_frame_stays_open_past_both_limits_and_takes_the_next_event() {
    // Arrange: an attempt after event 1 on a quiet session; the far end is heard.
    let (mut machine, _) = FollowMachine::after_baseline(HISTORY, EventNumber(1), at(0));
    let confirmed = machine.on_attempt_heard();

    // Act: quiet past the first-frame limit and the whole opening limit, then an event.
    let at_attempt_limit = machine.on_tick(at(5_000));
    let at_open_limit = machine.on_tick(at(30_000));
    let event = machine.on_event(EventNumber(2), 1);

    // Assert
    assert!(confirmed);
    assert_eq!(at_attempt_limit, None);
    assert_eq!(at_open_limit, None);
    assert_eq!(machine.next_deadline(), None);
    assert_eq!(event, FollowEffect::HandOn(EventNumber(2)));
}

#[test]
fn hearing_the_far_end_confirms_only_an_opening_attempt() {
    // Arrange: a live follow, and one lost and waiting.
    let (mut live, _) = FollowMachine::after_baseline(HISTORY, EventNumber(1), at(0));
    live.on_event(EventNumber(2), 1);
    let (mut waiting, _) = FollowMachine::after_baseline(HISTORY, EventNumber(1), at(0));
    waiting.on_link_lost();

    // Act
    let live_confirmed = live.on_attempt_heard();
    let waiting_confirmed = waiting.on_attempt_heard();

    // Assert: nothing changes outside an opening attempt, and nothing is counted refused.
    assert!(!live_confirmed);
    assert!(!waiting_confirmed);
    assert_eq!(live.state(), FollowState::Live);
    assert_eq!(waiting.state(), FollowState::Waiting);
    assert_eq!(live.refused_events() + waiting.refused_events(), 0);
}
