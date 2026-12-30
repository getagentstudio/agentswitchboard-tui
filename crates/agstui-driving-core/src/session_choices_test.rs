use super::*;
use ChoicesFailureKind as Failure;
use SessionChoicesEvent as Event;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use state_machine_core::check_state_machine_transitions;

const STATES: [SessionChoicesState; 11] = [
    Idle,
    Loading,
    Loaded,
    NotLoadedFallback,
    StaleRetained,
    Unavailable(Reason::OlderGateway),
    Unavailable(Reason::OlderRouter),
    Unavailable(Reason::Refused),
    Unavailable(Reason::ReadFailed),
    Unavailable(Reason::CodexDisconnected),
    Unavailable(Reason::NoCatalogue),
];

fn events() -> Vec<Event> {
    let mut events = vec![
        Event::FocusChanged,
        Event::ReadStarted,
        Event::Reconnected,
        Event::ConnectionLost,
        Event::FallbackCatalogArrived,
    ];
    events.extend(
        [
            Failure::OlderGateway,
            Failure::OlderRouter,
            Failure::Refused,
            Failure::CodexDisconnected,
            Failure::TransportFailed,
        ]
        .map(Event::ReadFailed),
    );
    events.extend((0..32).map(|bits| {
        Event::ReplyReceived(ChoicesFacts {
            loaded: bits & 1 != 0,
            has_choices: bits & 2 != 0,
            can_change_settings: bits & 4 != 0,
            codex_disconnected: bits & 8 != 0,
            has_fallback_catalog: bits & 16 != 0,
        })
    }));
    events
}

#[test]
fn declared_edges_cover_all_states_and_fact_combinations() {
    let cases = STATES
        .into_iter()
        .flat_map(|state| events().into_iter().map(move |event| (state, event)));
    assert_eq!(
        check_state_machine_transitions::<SessionChoices>(cases),
        Ok(())
    );
}

// The picker contract, indexed by the visible result. Failures that remove
// authority must never publish a cached list, even after a successful read.
fn expected(
    before: SessionChoicesState,
    event: Event,
) -> Option<(SessionChoicesState, Vec<SessionChoicesEffect>)> {
    let has_report = matches!(before, Loaded | StaleRetained);
    let unavailable = |reason| (Unavailable(reason), vec![PublishNotice(reason)]);
    let retry = || {
        (
            Unavailable(Reason::ReadFailed),
            vec![PublishNotice(Reason::ReadFailed), ScheduleRetry],
        )
    };
    let stale = || (StaleRetained, vec![PublishStale, ScheduleRetry]);
    Some(match event {
        Event::FocusChanged => (Idle, vec![ClearNotice]),
        Event::ReadStarted | Event::Reconnected => (
            if before == Idle { Loading } else { before },
            vec![FetchCapabilities],
        ),
        Event::ConnectionLost => {
            if has_report {
                (StaleRetained, vec![PublishStale])
            } else {
                retry()
            }
        }
        Event::FallbackCatalogArrived => {
            return (before == NotLoadedFallback)
                .then_some((before, vec![PublishFallback, ClearNotice]));
        }
        Event::ReadFailed(_) | Event::ReplyReceived(_) if before == Idle => return None,
        Event::ReadFailed(kind) => match kind {
            Failure::OlderGateway => unavailable(Reason::OlderGateway),
            Failure::OlderRouter => unavailable(Reason::OlderRouter),
            Failure::Refused => unavailable(Reason::Refused),
            Failure::CodexDisconnected => unavailable(Reason::CodexDisconnected),
            Failure::TransportFailed => {
                if has_report {
                    stale()
                } else {
                    retry()
                }
            }
        },
        Event::ReplyReceived(f) => match (
            f.codex_disconnected,
            f.has_choices,
            f.loaded,
            f.can_change_settings,
            f.has_fallback_catalog,
        ) {
            (true, _, _, _, _) => unavailable(Reason::CodexDisconnected),
            (false, true, _, _, _) => (Loaded, vec![PublishAuthoritative, ClearNotice]),
            (false, false, true, _, _) => {
                if has_report {
                    stale()
                } else {
                    unavailable(Reason::NoCatalogue)
                }
            }
            (false, false, false, false, _) => unavailable(Reason::Refused),
            (false, false, false, true, true) => {
                (NotLoadedFallback, vec![PublishFallback, ClearNotice])
            }
            (false, false, false, true, false) => {
                (NotLoadedFallback, vec![FetchEndpointFallback, ClearNotice])
            }
        },
    })
}

#[test]
fn focused_picker_matches_contract_through_refresh_histories() {
    let events = events();
    let table = SessionChoices::transitions();
    let mut counts = vec![0usize; table.len()];
    let mut reach = ReachTracker::new(&[
        "idle",
        "loading",
        "loaded",
        "fallback",
        "stale",
        "unavailable",
        "upgrade",
        "late reply",
        "late failure",
        "late fallback",
        "older gateway",
        "older router",
        "refused",
        "read failed",
        "codex",
        "no catalogue",
        "fetch fallback",
        "serve fallback",
    ]);
    hegel::Hegel::new(|case| {
        // Start from each possible snapshot. Draw a history then check every
        // possible continuation of each prefix, including late completions.
        for state in STATES {
            let mut machine = SessionChoices { state };
            let steps = case.draw(gs::integers::<u8>().min_value(1).max_value(12));
            for _ in 0..steps {
                let before = machine.state();
                let chosen = case.draw(gs::integers::<usize>().max_value(events.len() - 1));
                for (index, &event) in events.iter().enumerate() {
                    let result = SessionChoices::transition(&before, event);
                    let mut candidate = SessionChoices { state: before };
                    let effects = candidate.apply(event);
                    if let Some((after, wanted)) = expected(before, event) {
                        assert_eq!(result, Ok((after, wanted.clone())), "{before:?} {event:?}");
                        assert_eq!((candidate.state(), &effects), (after, &wanted));
                        let edge = Transition {
                            from: before.state_tag(),
                            event: event.event_tag(),
                            to: after.state_tag(),
                            terminal: false,
                        };
                        counts[table.iter().position(|e| *e == edge).unwrap()] += 1;
                        reach.mark(after.state_tag());
                        if before == NotLoadedFallback && after == Loaded {
                            reach.mark("upgrade");
                        }
                        if let Unavailable(reason) = after {
                            reach.mark(match reason {
                                Reason::OlderGateway => "older gateway",
                                Reason::OlderRouter => "older router",
                                Reason::Refused => "refused",
                                Reason::ReadFailed => "read failed",
                                Reason::CodexDisconnected => "codex",
                                Reason::NoCatalogue => "no catalogue",
                            });
                        }
                        if effects.contains(&FetchEndpointFallback) {
                            reach.mark("fetch fallback");
                        }
                        if effects.contains(&PublishFallback) {
                            reach.mark("serve fallback");
                        }
                    } else {
                        assert_eq!(result, Err(TransitionError::Stale));
                        assert_eq!(candidate.state(), before);
                        assert!(effects.is_empty());
                        reach.mark(match event {
                            Event::ReplyReceived(_) => "late reply",
                            Event::ReadFailed(_) => "late failure",
                            Event::FallbackCatalogArrived => "late fallback",
                            Event::ReadStarted
                            | Event::ConnectionLost
                            | Event::FocusChanged
                            | Event::Reconnected => panic!("unexpected refusal"),
                        });
                    }
                    if index == chosen {
                        machine = candidate;
                    }
                }
            }
        }
    })
    .settings(campaign_settings("session_choices", 128))
    .run();
    eprintln!("declared edge counts: {counts:?}; {reach:?}");
    assert!(counts.iter().all(|n| *n > 0));
    reach.assert_all_reached();
}

#[test]
fn refresh_failure_and_empty_retry_preserve_the_report_until_recovery() {
    let catalog = ChoicesFacts {
        loaded: true,
        has_choices: true,
        can_change_settings: true,
        codex_disconnected: false,
        has_fallback_catalog: false,
    };
    let empty = ChoicesFacts {
        has_choices: false,
        ..catalog
    };
    let mut machine = SessionChoices::default();
    for event in [
        Event::ReadStarted,
        Event::ReplyReceived(catalog),
        Event::ReadStarted,
        Event::ReadFailed(Failure::TransportFailed),
        Event::ReadStarted,
        Event::ReplyReceived(empty),
        Event::ReadStarted,
        Event::ReplyReceived(catalog),
    ] {
        let effects = machine.apply(event);
        if event == Event::ReadFailed(Failure::TransportFailed)
            || event == Event::ReplyReceived(empty)
        {
            assert_eq!(machine.state(), StaleRetained);
            assert_eq!(effects, [PublishStale, ScheduleRetry]);
        }
    }
    assert_eq!(machine.state(), Loaded);
}
