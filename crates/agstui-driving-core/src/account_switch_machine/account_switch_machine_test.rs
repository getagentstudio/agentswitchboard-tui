use super::*;
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionAccountQuotaSummary, SessionAccountRoutingMode,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;

use super::account_order::{
    History, changed, expect_submit, finish_progress, request, stalled_pair, superseded,
};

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
        "event denied",
        "event conflict",
        "event collision",
        "event lock",
        "event stalled",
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
    use AccountSwitchPhase as P;
    use History as H;
    let history = tc.draw(gs::sampled_from(vec![
        H::Race,
        H::Lock,
        H::Refusal,
        H::PendingReply,
        H::StaleReply,
        H::SessionChange,
        H::Uncertain,
        H::Stalled,
        H::Cold,
        H::LateAccepted,
        H::Superseded,
        H::Progress,
        H::EventLock,
        H::EventRefusal,
        H::EventStall,
    ]));
    let id = request(tc.draw(gs::integers::<u64>()));
    let profile = tc.draw(gs::integers::<u64>()).to_string();
    let timing = match history {
        H::EventLock | H::EventRefusal | H::EventStall | H::Race | H::Stalled | H::Superseded => {
            Timing::AtTurnEnd
        }
        _ => tc.draw(gs::sampled_from(vec![
            Timing::AtTurnEnd,
            Timing::CancelActiveTurnAndContinue,
        ])),
    };
    let submitting = State::Submitting {
        request: RetrySwitchRequest {
            request_id: id.clone(),
            target_profile_id: profile.clone(),
            timing,
        },
    };
    let switch_id = request(9);
    let answer = |reply| Event::SwitchAnswered {
        request_id: id.clone(),
        reply,
    };
    let deliver = |outcome| transition(submitting.clone(), answer(AccountReply::Answer(outcome)));
    let accepted = || Outcome::Accepted {
        switch_id: switch_id.clone(),
        phase: P::PendingAtTurnEnd,
        warnings: vec![],
    };
    let in_progress = || {
        let (state, effects) = deliver(accepted());
        assert!(effects.is_empty());
        assert_eq!(
            state,
            State::InProgress {
                switch_id: switch_id.clone(),
                target_profile_id: profile.clone(),
                timing: Some(timing),
                phase: P::PendingAtTurnEnd,
                warnings: vec![]
            }
        );
        state
    };
    let event_only = |outcome| transition(in_progress(), changed(View::Idle, Some(outcome)));
    let rollback = || {
        changed(
            View::RollbackPending {
                switch_id: switch_id.clone(),
                request_id: id.clone(),
                from_profile_id: "source".into(),
                to_profile_id: profile.clone(),
                timing,
                reason: "busy".into(),
            },
            None,
        )
    };
    let switching = |phase| {
        changed(
            View::Switching {
                switch_id: switch_id.clone(),
                target_profile_id: profile.clone(),
                phase,
            },
            None,
        )
    };
    let uncertain = || transition(submitting.clone(), answer(AccountReply::Uncertain)).0;
    match history {
        H::Race => {
            let follow_first = tc.draw(gs::booleans());
            stalled_pair(submitting, &id, &profile, follow_first);
            reach.mark(if follow_first {
                "follow first"
            } else {
                "reply first"
            });
        }
        H::Lock | H::EventLock => {
            let outcome = Outcome::WaitingForLock {
                switch_id: switch_id.clone(),
                reason: "busy".into(),
            };
            let by_event = matches!(history, H::EventLock);
            let step = if by_event {
                event_only(outcome)
            } else {
                deliver(outcome)
            };
            assert_eq!(step, (State::WaitingForLock, vec![]));
            reach.mark(if by_event { "event lock" } else { "lock" });
        }
        H::Refusal | H::EventRefusal => {
            let (code, label) = tc.draw(gs::sampled_from(vec![
                (Code::PermissionDenied, "event denied"),
                (Code::RequestIdConflict, "event conflict"),
                (Code::TargetCollision, "event collision"),
            ]));
            let outcome = Outcome::Refused { code };
            let by_event = matches!(history, H::EventRefusal);
            let step = if by_event {
                event_only(outcome)
            } else {
                deliver(outcome)
            };
            assert_eq!(step, (State::Unavailable { reason: Some(code) }, vec![]));
            reach.mark(if by_event { label } else { "refusal" });
        }
        H::Stalled | H::EventStall => {
            let outcome = Outcome::Refused {
                code: Code::TurnStalledUseCancelAndContinue,
            };
            let by_event = matches!(history, H::EventStall);
            let (state, effects) = if by_event {
                event_only(outcome)
            } else {
                deliver(outcome)
            };
            assert!(effects.is_empty());
            assert_eq!(
                state,
                State::Stalled {
                    target_profile_id: profile.clone()
                }
            );
            let next = if id == request(0) {
                request(1)
            } else {
                request(0)
            };
            expect_submit(
                transition(
                    state,
                    Event::UseCancelAndContinue {
                        request_id: next.clone(),
                    },
                ),
                &next,
                &profile,
                Timing::CancelActiveTurnAndContinue,
            );
            reach.mark(if by_event { "event stalled" } else { "stalled" });
        }
        H::PendingReply | H::Cold => {
            let cold = matches!(history, H::Cold);
            let (pending, effects) = if cold {
                transition(State::LoadingOptions { generation: 5 }, rollback())
            } else {
                deliver(Outcome::RollbackPending {
                    switch_id: switch_id.clone(),
                    reason: "busy".into(),
                })
            };
            assert!(effects.is_empty());
            expect_submit(
                transition(pending, Event::RetryRollback),
                &id,
                &profile,
                timing,
            );
            reach.mark(if cold { "cold" } else { "rollback reply" });
        }
        H::StaleReply => {
            let stale = Event::SwitchAnswered {
                request_id: format!("{id}-old"),
                reply: AccountReply::Uncertain,
            };
            assert_eq!(transition(submitting.clone(), stale), (submitting, vec![]));
            reach.mark("stale");
        }
        H::SessionChange => {
            let (closed, effects) = transition(submitting, Event::SessionChanged);
            assert_eq!(effects, [Effect::CloseDialog]);
            assert_eq!(
                transition(closed, answer(AccountReply::Uncertain)),
                (State::Closed, vec![])
            );
            reach.mark("isolation");
        }
        H::Uncertain => {
            expect_submit(
                transition(uncertain(), Event::RetryUncertain),
                &id,
                &profile,
                timing,
            );
            reach.mark("uncertain");
        }
        H::Superseded => {
            superseded(in_progress(), &profile);
            reach.mark("superseded");
        }
        H::LateAccepted => {
            let (early, effects) = transition(submitting, switching(P::Moving));
            assert!(effects.is_empty());
            assert!(matches!(
                early,
                State::InProgress {
                    phase: P::Moving,
                    ..
                }
            ));
            assert_eq!(
                transition(early.clone(), answer(AccountReply::Answer(accepted()))),
                (early, vec![])
            );
            reach.mark("late accepted");
        }
        H::Progress => {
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
            let start = tc.draw(gs::sampled_from(vec![
                in_progress(),
                submitting.clone(),
                uncertain(),
            ]));
            let (live, effects) = transition(start.clone(), switching(phase));
            assert!(effects.is_empty());
            assert!(
                matches!(&live,State::InProgress{phase:p,timing:Some(t),..} if *p==phase && *t==timing)
            );
            reach.mark("progress");
            if tc.draw(gs::booleans()) {
                for prior in [start, live] {
                    let pending = transition(prior, rollback()).0;
                    expect_submit(
                        transition(pending, Event::RetryRollback),
                        &id,
                        &profile,
                        timing,
                    );
                }
                reach.mark("rollback");
            } else {
                finish_progress(tc, live, switch_id, profile, reach);
            }
        }
    }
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
