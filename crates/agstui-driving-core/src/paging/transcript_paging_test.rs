use super::{
    PagingFailure as Failure, TranscriptPaging, TranscriptPagingEffect as Effect,
    TranscriptPagingEvent as Event, TranscriptPagingState as State,
};
use agentstudio_gateway_contract::session_read_wire::StartAgainReason as Reason;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use state_machine_core::{
    EventTag, StateMachine, StateTag, TransitionError, check_state_machine_transitions,
};

const REASONS: [(Reason, &str); 6] = [
    (Reason::PinExpired, "expired"),
    (Reason::HistoryReplaced, "replaced"),
    (Reason::RangeDirty, "dirty"),
    (Reason::RunRestarted, "restarted"),
    (Reason::AttachmentChanged, "attachment"),
    (Reason::PositionUnknown, "unknown"),
];

const OLDER: Event = Event::RequestOlder {
    needs_fresh_cut: false,
    exhausted: false,
    blocked_too_large: false,
};
const MORE: Event = Event::PagePublished {
    satisfied: false,
    exhausted: false,
    blocked_too_large: false,
};

#[test]
fn missed_messages_need_a_fresh_cut_even_when_the_older_edge_is_blocked() {
    for mut job in [State::Idle, State::BlockedTooLarge] {
        check_step(
            &mut job,
            Event::RequestOlder {
                needs_fresh_cut: true,
                exhausted: false,
                blocked_too_large: true,
            },
            State::ResyncingFreshCut { older_reads: 0 },
            Effect::SendNewest,
        );
    }
}

fn identity_change(reason: Reason) -> bool {
    matches!(reason, Reason::HistoryReplaced | Reason::RunRestarted)
}

#[test]
fn a_restart_preserves_the_read_budget_only_for_a_continuous_boundary() {
    for (reason, _) in REASONS {
        let restart = Event::StartAgain(reason);
        for read in [1, 7, 8] {
            let mut job = State::Idle;
            let mut sends = vec![job.advance(OLDER)];
            for _ in 1..read {
                sends.push(job.advance(MORE));
            }
            if identity_change(reason) {
                assert_eq!(sends, vec![Some(Effect::SendOlder); usize::from(read)]);
                check_step(
                    &mut job,
                    restart,
                    State::ReplacingHistory { older_reads: read },
                    Effect::SendReplacementNewest,
                );
                for reply in [MORE, FINAL_PAGE, restart, Event::ReplacementPublished] {
                    let mut replacing = job;
                    check_replacement(&mut replacing, reply);
                }
                let expired = Event::StartAgain(Reason::PinExpired);
                check_failure(&mut job, expired, Failure::ResyncExhausted);
                continue;
            }
            sends.push(job.advance(restart));
            assert_eq!(job, State::ResyncingFreshCut { older_reads: read });
            for _ in read..8 {
                sends.push(job.advance(MORE));
            }
            let mut expected = vec![Some(Effect::SendOlder); 8];
            expected.insert(usize::from(read), Some(Effect::SendNewest));
            assert_eq!(sends, expected);
            let mut satisfied = job;
            let mut ready = job;
            check_step(&mut ready, READY_PAGE, State::Idle, Effect::RespondReady);
            check_step(
                &mut satisfied,
                FINAL_PAGE,
                State::Exhausted,
                Effect::RespondReady,
            );
            check_step(
                &mut satisfied,
                OLDER,
                State::Exhausted,
                Effect::RespondEmptyExhausted,
            );
            for event in [MORE, restart] {
                let mut refused = job;
                check_failure(&mut refused, event, Failure::ResyncExhausted);
            }
        }
        let mut job = State::Idle;
        check_step(
            &mut job,
            fresh_request(false),
            State::ResyncingFreshCut { older_reads: 0 },
            Effect::SendNewest,
        );
        if identity_change(reason) {
            check_replacement(&mut job, restart);
        } else {
            check_failure(&mut job, restart, Failure::ResyncExhausted);
        }
    }
}

const READY_PAGE: Event = Event::PagePublished {
    satisfied: true,
    exhausted: false,
    blocked_too_large: false,
};
const FINAL_PAGE: Event = Event::PagePublished {
    satisfied: true,
    exhausted: true,
    blocked_too_large: false,
};

fn fresh_request(blocked_too_large: bool) -> Event {
    Event::RequestOlder {
        needs_fresh_cut: true,
        exhausted: false,
        blocked_too_large,
    }
}

fn check_replacement(job: &mut State, event: Event) {
    check_step(job, event, State::Idle, Effect::RespondReplacement);
}

fn check_step(state: &mut State, event: Event, next: State, effect: Effect) {
    let before = *state;
    assert_eq!(state.advance(event), Some(effect), "{before:?} + {event:?}");
    assert_eq!(*state, next, "{before:?} + {event:?}");
}

fn check_failure(state: &mut State, event: Event, reason: Failure) {
    check_step(
        state,
        event,
        State::Failed(reason),
        Effect::RespondFailure(reason),
    );
}

// Draw when the pin is lost and when the caller's boundary appears independently.
// The oracle schedules replies by their position in the history, without reading
// the production counter or its limit.
#[test]
fn generated_jobs_keep_one_cut_and_eight_older_reads_across_recovery() {
    let mut labels = REASONS.map(|(_, label)| label).to_vec();
    labels.extend([
        "newest restart",
        "older restart",
        "second cut",
        "second cut after older",
        "read cap",
        "read cap after restart",
        "ready",
        "final rows",
        "exhausted",
        "too large newest",
        "too large older",
        "superseded",
        "transport",
        "invalid",
        "reset",
        "needs fresh cut",
        "blocked fresh cut",
        "replacement on newest",
        "replacement on fresh cut",
        "replacement published",
        "replacement supersedes boundary",
        "identity change after cut",
        "identity change after older",
        "identity change during replacement",
        "continuous restart during replacement",
        "overlap refused",
        "stale reply",
    ]);
    let mut reach = ReachTracker::new(&labels);
    hegel::Hegel::new(|case| {
        let mut state = State::default();
        let start = case.draw(gs::integers::<u8>().max_value(2));
        let (mut reads, mut cut) = match start {
            0 => {
                check_step(
                    &mut state,
                    Event::RequestNewest,
                    State::FetchingNewest,
                    Effect::SendNewest,
                );
                (0, false)
            }
            1 => {
                check_step(
                    &mut state,
                    OLDER,
                    State::FetchingOlder {
                        older_reads: 1,
                        resync_taken: false,
                    },
                    Effect::SendOlder,
                );
                (1, false)
            }
            _ => {
                let blocked_too_large = case.draw(gs::booleans());
                let request = fresh_request(blocked_too_large);
                check_step(
                    &mut state,
                    request,
                    State::ResyncingFreshCut { older_reads: 0 },
                    Effect::SendNewest,
                );
                reach.mark(if blocked_too_large {
                    "blocked fresh cut"
                } else {
                    "needs fresh cut"
                });
                (0, true)
            }
        };
        // Zero places a restart on the initial read. Values past eight let
        // jobs end at their boundary or hit the cap without a restart.
        let first = case.draw(gs::integers::<u8>().max_value(10));
        let second = first + 1 + case.draw(gs::integers::<u8>().max_value(10));
        let finish = case.draw(gs::integers::<u8>().max_value(11));
        for step in 0..=10 {
            if case.draw(gs::booleans()) {
                let unchanged = state;
                check_step(
                    &mut state,
                    OLDER,
                    unchanged,
                    Effect::RespondFailure(Failure::InvalidPage),
                );
                reach.mark("overlap refused");
            }
            if step == first || step == second {
                let (reason, label) =
                    REASONS[case.draw(gs::integers::<usize>().max_value(REASONS.len() - 1))];
                let event = Event::StartAgain(reason);
                if identity_change(reason) {
                    if cut {
                        let after_older = matches!(state, State::FetchingOlder { .. });
                        check_step(&mut state, event, State::Idle, Effect::RespondReplacement);
                        reach.mark(if after_older {
                            "identity change after older"
                        } else {
                            "identity change after cut"
                        });
                    } else {
                        check_step(
                            &mut state,
                            event,
                            State::ReplacingHistory { older_reads: reads },
                            Effect::SendReplacementNewest,
                        );
                        reach.mark(label);
                        let reply = case.draw(gs::integers::<u8>().max_value(9));
                        match reply {
                            0 => {
                                let (next, _) = REASONS[case
                                    .draw(gs::integers::<usize>().max_value(REASONS.len() - 1))];
                                let retry = Event::StartAgain(next);
                                if identity_change(next) {
                                    check_replacement(&mut state, retry);
                                    reach.mark("identity change during replacement");
                                } else {
                                    check_failure(&mut state, retry, Failure::ResyncExhausted);
                                    reach.mark("continuous restart during replacement");
                                }
                            }
                            1 => {
                                check_replacement(&mut state, Event::ReplacementPublished);
                                reach.mark("replacement published");
                            }
                            2..=4 => {
                                let page = Event::PagePublished {
                                    satisfied: case.draw(gs::booleans()),
                                    exhausted: case.draw(gs::booleans()),
                                    blocked_too_large: case.draw(gs::booleans()),
                                };
                                check_replacement(&mut state, page);
                                reach.mark("replacement supersedes boundary");
                            }
                            _ => check_ending(&mut state, reply - 2, &mut reach),
                        }
                    }
                    break;
                }
                if cut {
                    let after_older = matches!(state, State::FetchingOlder { .. });
                    check_failure(&mut state, event, Failure::ResyncExhausted);
                    reach.mark(if after_older {
                        "second cut after older"
                    } else {
                        "second cut"
                    });
                    break;
                }
                check_step(
                    &mut state,
                    event,
                    State::ResyncingFreshCut { older_reads: reads },
                    Effect::SendNewest,
                );
                reach.mark(label);
                reach.mark(if reads == 0 {
                    "newest restart"
                } else {
                    "older restart"
                });
                cut = true;
            } else if !matches!(state, State::FetchingOlder { .. })
                && case.draw(gs::integers::<u8>().max_value(5)) == 0
            {
                check_step(
                    &mut state,
                    Event::ReplacementPublished,
                    State::Idle,
                    Effect::RespondReplacement,
                );
                reach.mark(if cut {
                    "replacement on fresh cut"
                } else {
                    "replacement on newest"
                });
                break;
            } else if step == finish {
                let outcome = case.draw(gs::integers::<u8>().max_value(7));
                check_ending(&mut state, outcome, &mut reach);
                break;
            } else if reads == 8 {
                check_failure(&mut state, MORE, Failure::ResyncExhausted);
                reach.mark(if cut {
                    "read cap after restart"
                } else {
                    "read cap"
                });
                break;
            } else {
                reads += 1;
                check_step(
                    &mut state,
                    MORE,
                    State::FetchingOlder {
                        older_reads: reads,
                        resync_taken: cut,
                    },
                    Effect::SendOlder,
                );
            }
        }
        assert!(matches!(
            state,
            State::Idle | State::Exhausted | State::BlockedTooLarge | State::Failed(_)
        ));
        let unchanged = state;
        check_step(
            &mut state,
            MORE,
            unchanged,
            Effect::RespondFailure(Failure::InvalidPage),
        );
        reach.mark("stale reply");
    })
    .settings(campaign_settings("transcript_paging", 2048))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

fn check_ending(state: &mut State, outcome: u8, reach: &mut ReachTracker) {
    let label = match outcome {
        0 => {
            check_step(state, READY_PAGE, State::Idle, Effect::RespondReady);
            "ready"
        }
        1 => {
            check_step(state, FINAL_PAGE, State::Exhausted, Effect::RespondReady);
            "final rows"
        }
        2 => {
            let empty = Event::PagePublished {
                satisfied: false,
                exhausted: true,
                blocked_too_large: false,
            };
            for event in [empty, OLDER] {
                check_step(
                    state,
                    event,
                    State::Exhausted,
                    Effect::RespondEmptyExhausted,
                );
            }
            "exhausted"
        }
        3 => {
            let is_newest = !matches!(state, State::FetchingOlder { .. });
            let refused = Effect::RespondFailure(Failure::MessageTooLarge);
            check_step(
                state,
                Event::MessageTooLarge { is_newest },
                State::BlockedTooLarge,
                refused,
            );
            check_step(state, OLDER, State::BlockedTooLarge, refused);
            if is_newest {
                "too large newest"
            } else {
                "too large older"
            }
        }
        4 => {
            check_failure(state, Event::Superseded, Failure::SessionChanged);
            "superseded"
        }
        5 => {
            check_failure(state, Event::TransportFailed, Failure::PageUnavailable);
            "transport"
        }
        6 => {
            check_failure(state, Event::InvalidPage, Failure::InvalidPage);
            "invalid"
        }
        _ => {
            assert_eq!(state.advance(Event::Reset), None);
            assert_eq!(*state, State::Idle);
            "reset"
        }
    };
    reach.mark(label);
}

fn state_samples() -> Vec<State> {
    let mut states = vec![
        State::Idle,
        State::FetchingNewest,
        State::Exhausted,
        State::BlockedTooLarge,
    ];
    states.extend(
        [
            Failure::SessionChanged,
            Failure::AttachmentRevoked,
            Failure::InvalidPage,
            Failure::MessageTooLarge,
            Failure::PageUnavailable,
            Failure::ResyncExhausted,
        ]
        .map(State::Failed),
    );
    // Public payloads can also be constructed outside a reachable history.
    for older_reads in 0..=u8::MAX {
        states.push(State::ResyncingFreshCut { older_reads });
        states.push(State::ReplacingHistory { older_reads });
        for resync_taken in [false, true] {
            states.push(State::FetchingOlder {
                older_reads,
                resync_taken,
            });
        }
    }
    states
}

fn events() -> Vec<Event> {
    let mut events = vec![
        Event::RequestNewest,
        Event::ReplacementPublished,
        Event::Reset,
        Event::Superseded,
        Event::TransportFailed,
        Event::InvalidPage,
        Event::MessageTooLarge { is_newest: true },
        Event::MessageTooLarge { is_newest: false },
    ];
    events.extend(REASONS.map(|(reason, _)| Event::StartAgain(reason)));
    for exhausted in [false, true] {
        for blocked_too_large in [false, true] {
            for flag in [false, true] {
                events.push(Event::RequestOlder {
                    needs_fresh_cut: flag,
                    exhausted,
                    blocked_too_large,
                });
                events.push(Event::PagePublished {
                    satisfied: flag,
                    exhausted,
                    blocked_too_large,
                });
            }
        }
    }
    events
}

#[test]
fn every_declared_transition_and_every_out_of_order_refusal() {
    let events = events();
    let cases = state_samples()
        .into_iter()
        .flat_map(|state| events.iter().map(move |&event| (state, event)));
    assert_eq!(
        check_state_machine_transitions::<TranscriptPaging>(cases.clone()),
        Ok(())
    );
    for (state, event) in cases {
        let reading = matches!(
            state,
            State::FetchingNewest
                | State::FetchingOlder { .. }
                | State::ResyncingFreshCut { .. }
                | State::ReplacingHistory { .. }
        );
        let starting = matches!(event, Event::RequestNewest | Event::RequestOlder { .. });
        let result = TranscriptPaging::transition(&state, event);
        let mut job = state;
        if event == Event::Reset {
            assert_eq!(result, Ok((State::Idle, vec![])));
            assert_eq!(job.advance(event), None);
            assert_eq!(job, State::Idle);
        } else if starting == reading
            || (event == Event::ReplacementPublished
                && matches!(state, State::FetchingOlder { .. }))
        {
            assert_eq!(
                result,
                Err(TransitionError::NotAllowed {
                    state: state.state_tag(),
                    event: event.event_tag()
                })
            );
            assert_eq!(
                job.advance(event),
                Some(Effect::RespondFailure(Failure::InvalidPage))
            );
            assert_eq!(job, state);
        } else {
            let (next, effects) = result.unwrap();
            assert_eq!(effects.len(), 1);
            assert_eq!(job.advance(event), Some(effects[0]));
            assert_eq!(job, next);
            if event == Event::ReplacementPublished
                || (matches!(state, State::ReplacingHistory { .. })
                    && matches!(event, Event::PagePublished { .. }))
            {
                assert_eq!(effects[0], Effect::RespondReplacement);
                assert_eq!(job, State::Idle);
                continue;
            }
            if let Event::PagePublished {
                satisfied,
                exhausted,
                blocked_too_large,
            } = event
            {
                let at_limit = matches!(
                    state,
                    State::FetchingOlder {
                        older_reads: 8..,
                        ..
                    } | State::ResyncingFreshCut { older_reads: 8.. }
                );
                let expected = match (satisfied, exhausted, blocked_too_large, at_limit) {
                    (true, _, _, _) => Effect::RespondReady,
                    (false, true, _, _) => Effect::RespondEmptyExhausted,
                    (false, false, true, _) => Effect::RespondFailure(Failure::MessageTooLarge),
                    (false, false, false, true) => Effect::RespondFailure(Failure::ResyncExhausted),
                    (false, false, false, false) => Effect::SendOlder,
                };
                assert_eq!(effects[0], expected, "{state:?} + {event:?}");
            }
        }
    }
}
