use super::*;
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionAccountQuotaSummary, SessionAccountRoutingMode,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;

fn changed(view: View, terminal_outcome: Option<Outcome>) -> Event {
    Event::FollowStateChanged(AccountStateChangedPayload {
        current_profile_id: None,
        current_label: None,
        switch_state: view,
        terminal_outcome,
    })
}
fn request(n: u64) -> String {
    format!("01938a3e-7c2d-7a11-8b22-{:012x}", n & 0xffff_ffff_ffff)
}
fn expect_submit(step: Step, id: &str, profile: &str, timing: Timing) -> State {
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
#[test]
fn account_switch_retries_preserve_the_intent_across_follow_races() {
    let mut reach = ReachTracker::new(&[
        "uncertain",
        "stale",
        "rollback",
        "cold",
        "progress",
        "stalled",
        "switched",
        "restored",
        "isolation",
        "reply first",
        "follow first",
        "lock",
        "refusal",
        "rollback reply",
        "late accepted",
        "superseded",
    ]);
    hegel::Hegel::new(|tc| retry_history(&tc, &mut reach))
        .settings(campaign_settings("account retry", 1000))
        .run();
    println!("{reach:?}");
    reach.assert_all_reached();
}

fn retry_history(tc: &hegel::TestCase, reach: &mut ReachTracker) {
    let id = request(tc.draw(gs::integers::<u64>()));
    let profile = tc.draw(gs::integers::<u64>()).to_string();
    let timing = tc.draw(gs::sampled_from(vec![
        Timing::AtTurnEnd,
        Timing::CancelActiveTurnAndContinue,
    ]));
    let submitting = State::Submitting {
        request: RetrySwitchRequest {
            request_id: id.clone(),
            target_profile_id: profile.clone(),
            timing,
        },
    };
    let answer = |reply| Event::SwitchAnswered {
        request_id: id.clone(),
        reply,
    };
    let follow_first = tc.draw(gs::booleans());
    stalled_pair(submitting.clone(), &id, &profile, follow_first);
    reach.mark(if follow_first {
        "follow first"
    } else {
        "reply first"
    });
    let switch_id = request(9);
    let deliver = |outcome| transition(submitting.clone(), answer(AccountReply::Answer(outcome)));
    assert_eq!(
        deliver(Outcome::WaitingForLock {
            switch_id: switch_id.clone(),
            reason: "busy".into()
        }),
        (State::WaitingForLock, vec![])
    );
    reach.mark("lock");
    let code = tc.draw(gs::sampled_from(vec![
        Code::PermissionDenied,
        Code::RequestIdConflict,
        Code::TargetCollision,
    ]));
    assert_eq!(
        deliver(Outcome::Refused { code }),
        (State::Unavailable { reason: Some(code) }, vec![])
    );
    reach.mark("refusal");
    let (pending, effects) = deliver(Outcome::RollbackPending {
        switch_id: switch_id.clone(),
        reason: "busy".into(),
    });
    assert!(effects.is_empty());
    expect_submit(
        transition(pending, Event::RetryRollback),
        &id,
        &profile,
        timing,
    );
    reach.mark("rollback reply");
    let stale = Event::SwitchAnswered {
        request_id: format!("{id}-old"),
        reply: AccountReply::Uncertain,
    };
    assert_eq!(
        transition(submitting.clone(), stale),
        (submitting.clone(), vec![])
    );
    reach.mark("stale");
    let (closed, effects) = transition(submitting.clone(), Event::SessionChanged);
    assert_eq!(effects, [Effect::CloseDialog]);
    assert_eq!(
        transition(closed, answer(AccountReply::Uncertain)),
        (State::Closed, vec![])
    );
    reach.mark("isolation");
    let error = transition(submitting.clone(), answer(AccountReply::Uncertain)).0;
    expect_submit(
        transition(error.clone(), Event::RetryUncertain),
        &id,
        &profile,
        timing,
    );
    reach.mark("uncertain");
    let stalled = transition(
        submitting.clone(),
        answer(AccountReply::Answer(Outcome::Refused {
            code: Code::TurnStalledUseCancelAndContinue,
        })),
    )
    .0;
    let next = if id == request(0) {
        request(1)
    } else {
        request(0)
    };
    expect_submit(
        transition(
            stalled,
            Event::UseCancelAndContinue {
                request_id: next.clone(),
            },
        ),
        &next,
        &profile,
        Timing::CancelActiveTurnAndContinue,
    );
    reach.mark("stalled");
    let rollback = || {
        changed(
            View::RollbackPending {
                request_id: id.clone(),
                switch_id: switch_id.clone(),
                from_profile_id: "source".into(),
                to_profile_id: profile.clone(),
                timing,
                reason: "busy".into(),
            },
            None,
        )
    };
    let cold = transition(State::LoadingOptions { generation: 5 }, rollback()).0;
    expect_submit(
        transition(cold, Event::RetryRollback),
        &id,
        &profile,
        timing,
    );
    reach.mark("cold");
    let accepted = transition(
        submitting.clone(),
        answer(AccountReply::Answer(Outcome::Accepted {
            switch_id: switch_id.clone(),
            phase: AccountSwitchPhase::PendingAtTurnEnd,
            warnings: vec![],
        })),
    )
    .0;
    use AccountSwitchPhase as P;
    let phase = tc.draw(gs::sampled_from(vec![
        P::PendingAtTurnEnd,
        P::RebindingAffinity,
        P::QuiescingSource,
        P::PreflightCollisionCheck,
        P::BackingUp,
        P::Moving,
        P::PinUpdating,
        P::OpeningTarget,
        P::QuiescingTargetForRollback,
        P::RollingBack,
        P::RollbackPending,
    ]));
    let (early, effects) = transition(
        submitting.clone(),
        changed(
            View::Switching {
                switch_id: switch_id.clone(),
                target_profile_id: profile.clone(),
                phase: P::Moving,
            },
            None,
        ),
    );
    assert!(effects.is_empty());
    assert!(matches!(
        early,
        State::InProgress {
            phase: P::Moving,
            ..
        }
    ));
    assert_eq!(
        transition(
            early.clone(),
            answer(AccountReply::Answer(Outcome::Accepted {
                switch_id: switch_id.clone(),
                phase: P::PendingAtTurnEnd,
                warnings: vec![]
            }))
        ),
        (early, vec![])
    );
    reach.mark("late accepted");
    superseded(accepted.clone(), &profile);
    reach.mark("superseded");
    let start = tc.draw(gs::sampled_from(vec![accepted, submitting, error]));
    let (live, effects) = transition(
        start.clone(),
        changed(
            View::Switching {
                switch_id: switch_id.clone(),
                target_profile_id: profile.clone(),
                phase,
            },
            None,
        ),
    );
    assert!(effects.is_empty());
    assert!(
        matches!(&live,State::InProgress{phase:p,timing:Some(t),..} if *p==phase && *t==timing)
    );
    reach.mark("progress");
    for prior in [start, live.clone()] {
        let pending = transition(prior, rollback()).0;
        expect_submit(
            transition(pending, Event::RetryRollback),
            &id,
            &profile,
            timing,
        );
    }
    reach.mark("rollback");
    let (outcome, tone, branch) = if tc.draw(gs::booleans()) {
        (
            Outcome::Switched {
                switch_id,
                from_profile_id: None,
                to_profile_id: profile,
                to_label: "new".into(),
                warnings: vec![],
            },
            NoticeTone::Success,
            "switched",
        )
    } else {
        (
            Outcome::RolledBack {
                switch_id,
                restored_profile_id: "source".into(),
                reason: "busy".into(),
            },
            NoticeTone::Info,
            "restored",
        )
    };
    let event = changed(View::Idle, Some(outcome));
    let (closed, effects) = transition(live, event.clone());
    assert_eq!(closed, State::Closed);
    assert!(
        matches!(effects.as_slice(),[Effect::RefreshCapabilities,Effect::ShowNotice{tone:t,..},Effect::CloseDialog] if *t==tone)
    );
    assert_eq!(transition(closed, event), (State::Closed, vec![]));
    reach.mark(branch);
}

#[test]
fn account_switch_selection_obeys_warnings_and_exclusions() {
    let mut reach = ReachTracker::new(&[
        "generation",
        "missing quota",
        "missing remaining",
        "open progress",
        "open rollback",
        "cold deferred",
        "cold cancel",
        "unsupported",
        "disabled",
        "current",
        "auth",
        "floor",
        "cooldown",
        "empty",
        "stale",
        "eligible",
        "cancel",
        "confirm",
        "older",
        "unavailable",
    ]);
    hegel::Hegel::new(|tc| {
        let generation = tc.draw(gs::integers::<u64>());
        let id = request(generation);
        let profile_id = generation.to_string();
        let stale = tc.draw(gs::booleans());
        let is_current = tc.draw(gs::booleans());
        let stalled = tc.draw(gs::booleans());
        let timestamp = tc
            .draw(gs::booleans())
            .then(|| tc.draw(gs::integers::<i64>()));
        let floor = tc.draw(gs::integers::<u16>().max_value(10000));
        let remaining = tc
            .draw(gs::booleans())
            .then(|| tc.draw(gs::integers::<u16>().max_value(10000)));
        let (eligibility, expected, label) = tc.draw(gs::sampled_from(vec![
            (Eligibility::Eligible, None, "eligible"),
            (Eligibility::AuthRequired, None, "auth"),
            (Eligibility::Disabled, None, "disabled"),
            (
                Eligibility::FloorProtected,
                Some(Warning::BelowWeeklyFloor {
                    floor_basis_points: floor,
                    remaining_basis_points: remaining,
                }),
                "floor",
            ),
            (
                Eligibility::Cooldown {
                    until_ms: timestamp,
                },
                Some(Warning::AccountInCooldown {
                    until_ms: timestamp,
                }),
                "cooldown",
            ),
            (
                Eligibility::Exhausted {
                    reset_at_ms: timestamp,
                },
                Some(Warning::QuotaExhausted {
                    reset_at_ms: timestamp,
                }),
                "empty",
            ),
        ]));
        let missing = label != "floor" && tc.draw(gs::booleans());
        let row = SessionAccountOption {
            profile_id: profile_id.clone(),
            label: "test".into(),
            is_current,
            eligibility,
            quota_summary: (!missing).then_some(SessionAccountQuotaSummary {
                remaining_basis_points: remaining,
                floor_basis_points: Some(floor),
                reset_at_ms: timestamp,
                observed_at_ms: None,
                stale,
                window_label: None,
                model_family: None,
            }),
        };
        let blocked = is_current || matches!(label, "auth" | "disabled");
        assert_eq!(selectable(&row), !blocked);
        let options = Box::new(Options {
            routing_mode: SessionAccountRoutingMode::ProxyV1Affinity,
            current_profile_id: None,
            current_label: None,
            turn_active: true,
            turn_stalled_on_quota: stalled,
            switch_state: View::Idle,
            accounts: vec![row],
            can_switch_in_place: true,
            requires_single_chat_move: false,
            supported_timings: vec![Timing::AtTurnEnd, Timing::CancelActiveTurnAndContinue],
            unavailable_reason: None,
        });
        let (loading, effects) = transition(State::Closed, Event::OpenRequested { generation });
        assert_eq!(effects, [Effect::FetchOptions { generation }]);
        assert_eq!(
            transition(
                loading.clone(),
                Event::OptionsAnswered {
                    generation: generation.wrapping_add(1),
                    reply: AccountReply::OlderRouter
                }
            ),
            (loading.clone(), vec![])
        );
        reach.mark("generation");
        for (reply, expected, label) in [
            (AccountReply::OlderRouter, State::OlderRouter, "older"),
            (
                AccountReply::Unavailable,
                State::Unavailable { reason: None },
                "unavailable",
            ),
        ] {
            assert_eq!(
                transition(
                    loading.clone(),
                    Event::OptionsAnswered { generation, reply }
                ),
                (expected, vec![])
            );
            reach.mark(label);
        }
        let open_view = |switch_state| {
            let mut snapshot = options.clone();
            snapshot.can_switch_in_place = false;
            snapshot.switch_state = switch_state;
            transition(
                loading.clone(),
                Event::OptionsAnswered {
                    generation,
                    reply: AccountReply::Answer(snapshot),
                },
            )
        };
        assert_eq!(
            open_view(View::Idle),
            (State::Unavailable { reason: None }, vec![])
        );
        reach.mark("unsupported");
        let active = View::Switching {
            switch_id: id.clone(),
            target_profile_id: profile_id.clone(),
            phase: AccountSwitchPhase::Moving,
        };
        assert_eq!(
            open_view(active),
            (
                State::InProgress {
                    switch_id: id.clone(),
                    target_profile_id: profile_id.clone(),
                    phase: AccountSwitchPhase::Moving,
                    timing: None,
                    warnings: vec![]
                },
                vec![]
            )
        );
        reach.mark("open progress");
        let carried = tc.draw(gs::sampled_from(vec![
            Timing::AtTurnEnd,
            Timing::CancelActiveTurnAndContinue,
        ]));
        let pending = View::RollbackPending {
            switch_id: id.clone(),
            request_id: id.clone(),
            from_profile_id: "old".into(),
            to_profile_id: profile_id.clone(),
            timing: carried,
            reason: "busy".into(),
        };
        let (state, effects) = open_view(pending);
        assert!(effects.is_empty());
        expect_submit(
            transition(state, Event::RetryRollback),
            &id,
            &profile_id,
            carried,
        );
        reach.mark("open rollback");
        reach.mark(match carried {
            Timing::AtTurnEnd => "cold deferred",
            Timing::CancelActiveTurnAndContinue => "cold cancel",
        });
        let choosing = transition(
            loading,
            Event::OptionsAnswered {
                generation,
                reply: AccountReply::Answer(options),
            },
        )
        .0;
        let mut timing = if stalled {
            Timing::CancelActiveTurnAndContinue
        } else {
            Timing::AtTurnEnd
        };
        assert!(matches!(choosing,State::Choosing{timing:t,..} if t==timing));
        let mut choice = transition(
            choosing,
            Event::SelectProfile {
                profile_id: profile_id.clone(),
            },
        )
        .0;
        if tc.draw(gs::booleans()) {
            timing = Timing::AtTurnEnd;
            choice = transition(choice, Event::SelectTiming { timing }).0;
        }
        let step = transition(
            choice.clone(),
            Event::RequestSwitch {
                request_id: id.clone(),
            },
        );
        if blocked {
            assert_eq!(step, (choice, vec![]));
            reach.mark(if is_current { "current" } else { label });
            return;
        }
        let warnings = (stale || missing)
            .then_some(Warning::QuotaReadingStale)
            .into_iter()
            .chain(expected)
            .collect::<Vec<_>>();
        if warnings.is_empty() {
            expect_submit(step, &id, &profile_id, timing);
        } else {
            assert!(matches!(&step.0,State::ConfirmingWarnings{warnings:w,..} if w==&warnings));
            assert!(step.1.is_empty());
            assert_eq!(
                transition(step.0.clone(), Event::CancelConfirmation),
                (choice, vec![])
            );
            reach.mark("cancel");
            expect_submit(
                transition(
                    step.0,
                    Event::ConfirmWarnings {
                        request_id: id.clone(),
                    },
                ),
                &id,
                &profile_id,
                timing,
            );
            reach.mark("confirm");
            if missing {
                reach.mark("missing quota");
            }
            if stale && !missing {
                reach.mark("stale");
            }
        }
        if !missing && remaining.is_none() {
            reach.mark("missing remaining");
        }
        reach.mark(label);
    })
    .settings(campaign_settings("account selection", 1000))
    .run();
    println!("{reach:?}");
    reach.assert_all_reached();
}

#[path = "account_order_test.rs"]
mod account_order;
use account_order::{stalled_pair, superseded};
