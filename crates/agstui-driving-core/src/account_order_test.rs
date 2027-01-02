use super::*;

pub(super) fn changed(view: View, terminal_outcome: Option<Outcome>) -> Event {
    Event::FollowStateChanged(AccountStateChangedPayload {
        current_profile_id: None,
        current_label: None,
        switch_state: view,
        terminal_outcome,
    })
}
pub(super) fn request(n: u64) -> String {
    format!("01938a3e-7c2d-7a11-8b22-{:012x}", n & 0xffff_ffff_ffff)
}
pub(super) fn expect_submit(step: Step, id: &str, profile: &str, timing: Timing) -> State {
    let expected = RetrySwitchRequest {
        request_id: id.into(),
        target_profile_id: profile.into(),
        timing,
    };
    assert_eq!(step.0, State::Submitting { request: expected });
    assert_eq!(
        step.1,
        vec![Effect::SubmitSwitch {
            request_id: id.into(),
            target_profile_id: profile.into(),
            timing
        }]
    );
    step.0
}

pub(super) fn stalled_pair(submitting: State, id: &str, profile: &str, follow_first: bool) {
    let refusal = Outcome::Refused {
        code: Code::TurnStalledUseCancelAndContinue,
    };
    let follow = changed(View::Idle, Some(refusal.clone()));
    let reply = Event::SwitchAnswered {
        request_id: id.into(),
        reply: AccountReply::Answer(refusal),
    };
    let mut state = submitting;
    for event in if follow_first {
        [follow, reply]
    } else {
        [reply, follow]
    } {
        let (next, effects) = transition(state, event);
        assert_eq!(
            next,
            State::Stalled {
                target_profile_id: profile.into()
            }
        );
        assert!(effects.is_empty());
        state = next;
    }
    let fresh = if id == request(1) {
        request(2)
    } else {
        request(1)
    };
    expect_submit(
        transition(
            state,
            Event::UseCancelAndContinue {
                request_id: fresh.clone(),
            },
        ),
        &fresh,
        profile,
        Timing::CancelActiveTurnAndContinue,
    );
}

#[test]
fn account_repair_stalled_in_both_orders() {
    for follow_first in [true, false] {
        stalled_pair(
            State::Submitting {
                request: RetrySwitchRequest {
                    request_id: request(0),
                    target_profile_id: "green".into(),
                    timing: Timing::AtTurnEnd,
                },
            },
            &request(0),
            "green",
            follow_first,
        );
    }
}
pub(super) fn superseded(prior: State, target: &str) {
    let new = View::Switching {
        switch_id: request(10),
        target_profile_id: target.into(),
        phase: AccountSwitchPhase::QuiescingSource,
    };
    let event = changed(
        new,
        Some(Outcome::Refused {
            code: Code::SupersededByNewSwitch,
        }),
    );
    assert_eq!(
        transition(prior, event),
        (
            State::InProgress {
                switch_id: request(10),
                target_profile_id: target.into(),
                phase: AccountSwitchPhase::QuiescingSource,
                timing: None,
                warnings: vec![]
            },
            vec![]
        )
    );
}
#[test]
fn account_repair_superseded_event_follows_the_replacement() {
    superseded(
        State::InProgress {
            switch_id: request(9),
            target_profile_id: "old".into(),
            timing: Some(Timing::AtTurnEnd),
            phase: AccountSwitchPhase::PendingAtTurnEnd,
            warnings: vec![],
        },
        "new",
    );
}
