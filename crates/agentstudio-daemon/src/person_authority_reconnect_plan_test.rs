//! Exercise every transition from a reachable prefix, including ignored events.
use super::*;
use crate::person_authority_settings::{
    CredentialAcquisitionError, PersonUpgradeCredential, SpentBearerLedger, tests::settings,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;

macro_rules! row{
    ($name:literal,$($event:ident),+)=>{[$(concat!($name,"/",stringify!($event))),+]};
}
macro_rules! matrix{
    ($($state:literal),+)=>{[$(row!($state,Start,Issued,Waiting,Spent,Login,Unavailable,Target,Update,Closed,Success,Http401,Http503,Http429,Other,Transport,Ready,Stable,Ws1011,Ws4104,Ws1008,Lost,Refused,Scope,Elapsed)),+]};
}
const PAIRS: [[&str; 24]; 11] = matrix!(
    "initial", "dial", "sync", "ready", "retry", "waiting", "login", "denied", "scope", "target",
    "stop"
);

fn acquire(previous_outcome: Outcome) -> Action {
    Action::AcquireCredential { previous_outcome }
}

fn check_pair(plan: &mut PersonAuthorityReconnectPlan, event: Event) {
    let before = plan.state();
    let actions = plan.step(event);
    let after = plan.state();
    let active = matches!(before, State::Ready { .. } | State::Syncing);
    let mut expected = Vec::new();
    let next = match (before, event) {
        (State::Stopped, _) => State::Stopped,
        (_, Event::ProviderClosed) => {
            if active {
                expected.push(Action::FailClosed)
            }
            expected.push(Action::Stop);
            State::Stopped
        }
        (State::Initial, Event::CredentialIssued) => {
            expected.push(Action::Dial);
            State::Dialing
        }
        (State::Initial, Event::CredentialWaitingForFresh | Event::CredentialAlreadySpent) => {
            State::WaitingForFreshCredential
        }
        (State::Initial, Event::CredentialLoginRequired) => State::LoginRequired,
        (State::Initial, Event::CredentialTargetMismatch) => State::HaltedTargetMismatch,
        (State::Backoff { .. }, Event::ProviderUpdated | Event::BackoffElapsed) => {
            expected.push(acquire(Outcome::CentralUnavailable503));
            State::Initial
        }
        (
            State::WaitingForFreshCredential
            | State::LoginRequired
            | State::HaltedNotPermitted
            | State::HaltedScopeMismatch
            | State::HaltedTargetMismatch,
            Event::ProviderUpdated,
        ) => {
            expected.push(acquire(Outcome::Initial));
            State::Initial
        }
        (State::Dialing, Event::UpgradeSucceeded) => {
            expected.push(Action::StartSync);
            State::Syncing
        }
        (State::Syncing, Event::ReadyReached { now_ms }) => {
            expected.push(Action::ScheduleStabilityTimer {
                epoch: 1,
                delay_ms: 30000,
            });
            State::Ready {
                ready_since_ms: now_ms,
                ready_epoch: 1,
                backoff_reset: false,
            }
        }
        (State::Ready { ready_since_ms, .. }, Event::ReadyStabilityElapsed { epoch: 1 }) => {
            State::Ready {
                ready_since_ms,
                ready_epoch: 1,
                backoff_reset: true,
            }
        }
        (_, Event::ScopePersonMismatch) if active => {
            expected.push(Action::FailClosed);
            State::HaltedScopeMismatch
        }
        (_, Event::Close1008Policy | Event::TicketAuthorityRefusedNotPermitted) if active => {
            expected.push(Action::FailClosed);
            State::HaltedNotPermitted
        }
        (State::Initial, Event::CredentialProviderUnavailable)
        | (
            State::Dialing,
            Event::UpgradeRefused401
            | Event::UpgradeRefused503
            | Event::UpgradeRefused429 { .. }
            | Event::UpgradeRefusedOther { .. }
            | Event::DialTransportOrTimeout,
        )
        | (
            State::Ready { .. } | State::Syncing,
            Event::CloseOtherOrTransportError
            | Event::Close1011ResyncOrUnavailable
            | Event::Close4104PersonReconnect,
        ) => {
            if active {
                expected.push(Action::FailClosed)
            }
            let State::Backoff {
                delay_ms,
                min_cooldown_ms,
            } = after
            else {
                panic!("expected retry")
            };
            let (minimum, outcome) = match event {
                Event::CredentialProviderUnavailable => (0, Outcome::Initial),
                Event::UpgradeRefused401 => (0, Outcome::UpgradeRefused { status: 401 }),
                Event::UpgradeRefused503 => (0, Outcome::CentralUnavailable503),
                Event::UpgradeRefused429 { retry_after_ms } => (
                    retry_after_ms.unwrap_or_default().min(300000),
                    Outcome::UpgradeRefused { status: 429 },
                ),
                Event::UpgradeRefusedOther { status } => (0, Outcome::UpgradeRefused { status }),
                Event::DialTransportOrTimeout => (0, Outcome::TransportOrTimeout),
                _ => (0, Outcome::LinkLost),
            };
            assert_eq!(min_cooldown_ms, minimum);
            assert!((minimum.max(1000)..=minimum.max(1250)).contains(&delay_ms));
            expected.push(Action::ScheduleBackoff { delay_ms });
            if minimum > 0 {
                assert!(plan.step(Event::ProviderUpdated).is_empty());
                assert_eq!(plan.state(), after);
            }
            assert_eq!(plan.clone().step(Event::BackoffElapsed), [acquire(outcome)]);
            after
        }
        _ => before,
    };
    assert_eq!(after, next, "{before:?} + {event:?}");
    assert_eq!(actions, expected, "{before:?} + {event:?}");
    assert_eq!(plan.admitting(), matches!(after, State::Ready { .. }));
}

#[test]
fn all_reachable_state_event_pairs_obey_the_contract() {
    let mut reach = ReachTracker::new(&PAIRS.concat());
    hegel::Hegel::new(|case| {
        let seed = case.draw(gs::integers::<u64>());
        let now_ms = case.draw(gs::integers::<u64>());
        let status = case.draw(gs::integers::<u16>());
        let delay = case.draw(gs::integers::<u64>());
        let retry_after_ms = match case.draw(gs::integers::<u8>().max_value(6)) {
            0 => None,
            1 => Some(0),
            2 => Some(1000),
            3 => Some(1251),
            4 => Some(300000),
            5 => Some(u64::MAX),
            _ => Some(delay),
        };
        let events = [
            Event::Start,
            Event::CredentialIssued,
            Event::CredentialWaitingForFresh,
            Event::CredentialAlreadySpent,
            Event::CredentialLoginRequired,
            Event::CredentialProviderUnavailable,
            Event::CredentialTargetMismatch,
            Event::ProviderUpdated,
            Event::ProviderClosed,
            Event::UpgradeSucceeded,
            Event::UpgradeRefused401,
            Event::UpgradeRefused503,
            Event::UpgradeRefused429 { retry_after_ms },
            Event::UpgradeRefusedOther { status },
            Event::DialTransportOrTimeout,
            Event::ReadyReached { now_ms },
            Event::ReadyStabilityElapsed { epoch: 1 },
            Event::Close1011ResyncOrUnavailable,
            Event::Close4104PersonReconnect,
            Event::Close1008Policy,
            Event::CloseOtherOrTransportError,
            Event::TicketAuthorityRefusedNotPermitted,
            Event::ScopePersonMismatch,
            Event::BackoffElapsed,
        ];
        let mut initial = PersonAuthorityReconnectPlan::new(seed);
        assert!(initial.clone().step(Event::CredentialIssued).is_empty());
        assert_eq!(initial.step(Event::Start), [acquire(Outcome::Initial)]);
        let advance = |parent: &PersonAuthorityReconnectPlan, event| {
            let mut plan = parent.clone();
            let _ = plan.step(event);
            plan
        };
        let dial = advance(&initial, Event::CredentialIssued);
        let sync = advance(&dial, Event::UpgradeSucceeded);
        let ready = advance(&sync, Event::ReadyReached { now_ms });
        let sources = [
            initial.clone(),
            dial.clone(),
            sync.clone(),
            ready,
            advance(&dial, Event::UpgradeRefused503),
            advance(&initial, Event::CredentialWaitingForFresh),
            advance(&initial, Event::CredentialLoginRequired),
            advance(&sync, Event::Close1008Policy),
            advance(&sync, Event::ScopePersonMismatch),
            advance(&initial, Event::CredentialTargetMismatch),
            advance(&initial, Event::ProviderClosed),
        ];
        for (source, labels) in sources.iter().zip(PAIRS) {
            let observed = match source.state() {
                State::Initial => "initial",
                State::Dialing => "dial",
                State::Syncing => "sync",
                State::Ready { .. } => "ready",
                State::Backoff { .. } => "retry",
                State::WaitingForFreshCredential => "waiting",
                State::LoginRequired => "login",
                State::HaltedNotPermitted => "denied",
                State::HaltedScopeMismatch => "scope",
                State::HaltedTargetMismatch => "target",
                State::Stopped => "stop",
            };
            assert_eq!(labels[0].split_once('/').unwrap().0, observed);
            for (event, label) in events.into_iter().zip(labels) {
                check_pair(&mut source.clone(), event);
                reach.mark(label);
            }
        }
    })
    .settings(campaign_settings("person authority transitions", 1000))
    .run();
    reach.assert_all_reached();
    eprintln!("Person authority state/event coverage: {reach:?}");
}

#[test]
fn only_a_stable_live_epoch_resets_the_retry_sequence() {
    let mut reach = ReachTracker::new(&["lower", "upper", "stable", "stale", "single-shot"]);
    hegel::Hegel::new(|case| {
        let mut plan = PersonAuthorityReconnectPlan::new(case.draw(gs::integers::<u64>()));
        let now_ms = case.draw(gs::integers::<u64>());
        let wake = case.draw(gs::integers::<u8>()) % 2 == 1;
        let _ = plan.step(Event::Start);
        let _ = plan.step(Event::CredentialIssued);
        let _ = plan.step(Event::UpgradeRefused503);
        let next = if wake {
            Event::ProviderUpdated
        } else {
            Event::BackoffElapsed
        };
        assert_eq!(plan.step(next), [acquire(Outcome::CentralUnavailable503)]);
        let _ = plan.step(Event::CredentialProviderUnavailable);
        assert_eq!(
            plan.step(Event::BackoffElapsed),
            [acquire(Outcome::Initial)]
        );
        reach.mark("single-shot");
        let first = if wake { 1 } else { 2 };
        for epoch in 1..=8 {
            assert_eq!(plan.step(Event::CredentialIssued), [Action::Dial]);
            assert_eq!(plan.step(Event::UpgradeSucceeded), [Action::StartSync]);
            assert_eq!(
                plan.step(Event::ReadyReached { now_ms }),
                [Action::ScheduleStabilityTimer {
                    epoch,
                    delay_ms: 30000
                }]
            );
            let _ = plan.step(Event::ReadyStabilityElapsed { epoch: epoch - 1 });
            if epoch == 8 {
                let _ = plan.step(Event::ReadyStabilityElapsed { epoch });
            }
            let actions = plan.step(Event::Close1011ResyncOrUnavailable);
            let [Action::FailClosed, Action::ScheduleBackoff { delay_ms }] = actions.as_slice()
            else {
                panic!("missing ordered fence/retry")
            };
            let (lo, hi) = if epoch == 8 {
                (1000, 1250)
            } else {
                match first + epoch - 1 {
                    1 => (2000, 2500),
                    2 => (4000, 5000),
                    3 => (8000, 10000),
                    4 => (16000, 20000),
                    _ => (24000, 30000),
                }
            };
            assert!((lo..=hi).contains(delay_ms));
            reach.mark(if epoch == 8 { "stable" } else { "stale" });
            if lo == 24000 {
                reach.mark(if *delay_ms < 27000 { "lower" } else { "upper" });
            }
            assert_eq!(
                plan.step(Event::BackoffElapsed),
                [acquire(Outcome::LinkLost)]
            );
        }
    })
    .settings(campaign_settings(
        "authority stability and retry history",
        1000,
    ))
    .run();
    reach.assert_all_reached();
}

#[test]
fn the_dial_owner_only_issues_once_per_distinct_credential() {
    let target = settings();
    let mut reach = ReachTracker::new(&["dial", "duplicate"]);
    hegel::Hegel::new(|case| {
        let mut ledger = SpentBearerLedger::default();
        let mut plan = PersonAuthorityReconnectPlan::new(case.draw(gs::integers::<u64>()));
        let mut presented = std::collections::BTreeSet::new();
        let _ = plan.step(Event::Start);
        for _ in 0..case.draw(gs::integers::<u8>().min_value(2).max_value(24)) {
            let value = case.draw(gs::integers::<u8>().max_value(7));
            let credential =
                PersonUpgradeCredential::read(&target, value.to_string().as_bytes()).unwrap();
            let result = ledger.reserve_for_dial(credential);
            if presented.insert(value) {
                assert!(result.is_ok());
                assert_eq!(plan.step(Event::CredentialIssued), [Action::Dial]);
                let _ = plan.step(Event::DialTransportOrTimeout);
                let _ = plan.step(Event::BackoffElapsed);
                reach.mark("dial");
            } else {
                assert!(matches!(
                    result,
                    Err(CredentialAcquisitionError::AlreadySpent)
                ));
                assert!(plan.step(Event::CredentialAlreadySpent).is_empty());
                assert_eq!(plan.state(), State::WaitingForFreshCredential);
                let _ = plan.step(Event::ProviderUpdated);
                reach.mark("duplicate");
            }
            assert!(!plan.admitting());
        }
    })
    .settings(campaign_settings("authority spend history", 1000))
    .run();
    reach.assert_all_reached();
}
