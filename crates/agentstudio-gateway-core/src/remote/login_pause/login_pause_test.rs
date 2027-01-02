use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_wire::ConnectionNumber;
use futures_util::FutureExt;
use uuid::Uuid;

use super::{
    LOGIN_REQUIRED_FALLBACK_INITIAL, LOGIN_REQUIRED_FALLBACK_MAX, LinkLostStep,
    LoginPauseCoordinator, LoginPauseStatus, RenewalWakeOutcome,
};
use crate::remote::gateway_reconnect_plan::{
    FIRST_REDIAL_BACKOFF, ReconnectAction, ReconnectEvent, ReconnectMachine, ReconnectState,
};

fn marker(tag: u8) -> Uuid {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70;
    bytes[8] = 0x80;
    Uuid::from_bytes(bytes)
}

#[test]
fn pause_backoff_progresses_60_120_240_300_and_resets_on_wake_or_clear() {
    let coordinator = Arc::new(LoginPauseCoordinator::new());
    let mut now = LinkInstant::from_millis(10_000);
    let expected = [
        (true, 60_u64),
        (false, 120),
        (false, 240),
        (false, 300),
        (false, 300),
    ];
    for (idx, (want_entered, want_secs)) in expected.into_iter().enumerate() {
        let baseline = Some(marker(u8::try_from(idx + 1).unwrap()));
        let (entered, due_at) = coordinator.enter_or_advance_pause(now, baseline);
        assert_eq!(entered, want_entered);
        assert_eq!(due_at, now.after(Duration::from_secs(want_secs)));
        assert_eq!(
            coordinator.status(),
            LoginPauseStatus::Paused {
                generation: u64::try_from(idx + 1).unwrap(),
                backoff: Duration::from_secs(want_secs),
                next_probe_at: due_at,
                baseline_marker: baseline,
            }
        );
        now = due_at;
    }

    assert_eq!(coordinator.wake_for_generation(1), None);
    assert!(coordinator.is_paused());

    assert_eq!(coordinator.wake_for_generation(5), Some(1));
    assert_eq!(coordinator.status(), LoginPauseStatus::Active);

    let (entered, due_at) = coordinator.enter_or_advance_pause(now, None);
    assert!(entered);
    assert_eq!(due_at, now.after(LOGIN_REQUIRED_FALLBACK_INITIAL));

    coordinator.clear_pause_for_connection();
    assert_eq!(coordinator.status(), LoginPauseStatus::Active);
    let (entered, due_at) = coordinator.enter_or_advance_pause(now, None);
    assert!(entered);
    assert_eq!(due_at, now.after(Duration::from_secs(60)));
    assert_eq!(LOGIN_REQUIRED_FALLBACK_MAX, Duration::from_secs(300));
}

#[test]
fn apply_link_lost_contends_cleanly_with_try_claim_renewal_wake_for_both_winners() {
    let c1 = ConnectionNumber(1);
    let c2 = ConnectionNumber(2);
    let now = LinkInstant::from_millis(5_000);

    // Winner A1: reconnector wins apply_link_lost first on Pending(e) -> DialNow consumes Pending.
    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    coord.wake_now();
    match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::Action(action) => assert_eq!(action, ReconnectAction::DialNow),
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected settlement wait"),
    }
    assert!(coord.try_claim_renewal_wake(c1).is_none());

    // Winner A2-pre: renewal claims Pending(e), cancelled before dispatch -> Pending restored &
    // reconnector immediately transfers to DialNow with zero clock advance.
    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    coord.wake_now();
    let guard = coord.try_claim_renewal_wake(c1).unwrap();
    let wait = match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::AwaitSettlement(wait) => wait,
        LinkLostStep::Action(action) => panic!("expected AwaitSettlement, got {action:?}"),
    };
    assert_eq!(
        machine.state(),
        ReconnectState::Connected { connection: c1 }
    );
    drop(guard);
    assert!(wait.now_or_never().is_some());
    match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::Action(action) => assert_eq!(action, ReconnectAction::DialNow),
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected second settlement wait"),
    }

    // Winner A2-post: renewal dispatches to broker then cancels -> WaitBackoff(1 s).
    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    coord.wake_now();
    let guard = coord.try_claim_renewal_wake(c1).unwrap();
    coord.mark_renewal_wake_dispatched(guard.attempt_id());
    let wait = match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::AwaitSettlement(wait) => wait,
        LinkLostStep::Action(action) => panic!("expected AwaitSettlement, got {action:?}"),
    };
    drop(guard);
    assert!(wait.now_or_never().is_some());
    match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::Action(action) => {
            assert_eq!(action, ReconnectAction::WaitBackoff(FIRST_REDIAL_BACKOFF));
        }
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected second settlement wait"),
    }

    // Guard-drop order 1: renewal finishes TransientFailure BEFORE delayed ConnectionLost(c1).
    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    coord.wake_now();
    let guard = coord.try_claim_renewal_wake(c1).unwrap();
    coord.mark_renewal_wake_dispatched(guard.attempt_id());
    guard.finish(RenewalWakeOutcome::TransientFailure);
    match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::Action(action) => {
            assert_eq!(action, ReconnectAction::WaitBackoff(FIRST_REDIAL_BACKOFF));
        }
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected wait"),
    }

    // Unrelated ConnectionLost(c2) is never suppressed by RenewalDispatched(c1).
    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c2);
    coord.wake_now();
    let guard = coord.try_claim_renewal_wake(c1).unwrap();
    coord.mark_renewal_wake_dispatched(guard.attempt_id());
    guard.finish(RenewalWakeOutcome::TransientFailure);
    match coord.apply_link_lost(&mut machine, c2, now) {
        LinkLostStep::Action(action) => assert_eq!(action, ReconnectAction::DialNow),
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected wait"),
    }

    // AwaitingTicket loss (WaitBackoff) and stale loss (Idle) never consume Pending(e).
    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    assert_eq!(
        machine.apply(ReconnectEvent::LinkLost(c1)),
        ReconnectAction::DialNow
    );
    assert_eq!(
        machine.apply(ReconnectEvent::DialSucceeded(c2)),
        ReconnectAction::Idle
    );
    coord.wake_now();
    match coord.apply_link_lost(&mut machine, c1, now) {
        LinkLostStep::Action(action) => assert_eq!(action, ReconnectAction::Idle),
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected wait"),
    }
    match coord.apply_link_lost(&mut machine, c2, now) {
        LinkLostStep::Action(action) => {
            assert_eq!(action, ReconnectAction::WaitBackoff(FIRST_REDIAL_BACKOFF));
        }
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected wait"),
    }
    assert_eq!(
        coord.apply_reconnector_wake(&mut machine),
        ReconnectAction::DialNow
    );
}

#[test]
fn connection_lost_while_paused_preserves_remaining_delay_from_connected_and_awaiting_ticket() {
    let c1 = ConnectionNumber(1);
    let c2 = ConnectionNumber(2);
    let start = LinkInstant::from_millis(100_000);
    let later = start.after(Duration::from_secs(20));

    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    let (entered, due_at) = coord.enter_or_advance_pause(start, None);
    assert!(entered);
    assert_eq!(due_at, start.after(Duration::from_secs(60)));
    match coord.apply_link_lost(&mut machine, c1, later) {
        LinkLostStep::Action(action) => {
            assert_eq!(
                action,
                ReconnectAction::WaitBackoff(Duration::from_secs(40))
            );
        }
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected wait"),
    }

    let coord = Arc::new(LoginPauseCoordinator::new());
    let mut machine = ReconnectMachine::connected(c1);
    let _ = machine.apply(ReconnectEvent::LinkLost(c1));
    let _ = machine.apply(ReconnectEvent::DialSucceeded(c2));
    let _ = coord.enter_or_advance_pause(start, None);
    match coord.apply_link_lost(&mut machine, c2, later) {
        LinkLostStep::Action(action) => {
            assert_eq!(
                action,
                ReconnectAction::WaitBackoff(Duration::from_secs(40))
            );
        }
        LinkLostStep::AwaitSettlement(_) => panic!("unexpected wait"),
    }
    assert_eq!(
        machine.state(),
        ReconnectState::Disconnected {
            last_lost: c2,
            backoff: FIRST_REDIAL_BACKOFF,
        }
    );
}

#[test]
fn apply_link_lost_and_try_claim_renewal_wake_never_double_dispatch_across_threads() {
    use std::sync::Barrier;

    let now = LinkInstant::from_millis(1_000);
    for _ in 0..2_000 {
        let coordinator = Arc::new(LoginPauseCoordinator::new());
        coordinator.wake_now();
        let start = Arc::new(Barrier::new(2));

        let claim_coordinator = Arc::clone(&coordinator);
        let claim_start = Arc::clone(&start);
        let claimer = std::thread::spawn(move || {
            claim_start.wait();
            // Return the guard itself so it stays alive while `apply_link_lost` runs
            // (dropping it first would intentionally restore `Pending` pre-dispatch).
            claim_coordinator.try_claim_renewal_wake(ConnectionNumber(1))
        });

        let mut machine = ReconnectMachine::connected(ConnectionNumber(1));
        start.wait();
        let step = coordinator.apply_link_lost(&mut machine, ConnectionNumber(1), now);
        let renewal_guard = claimer.join().unwrap();
        let renewal_claimed = renewal_guard.is_some();
        let reconnector_dialed = matches!(step, LinkLostStep::Action(ReconnectAction::DialNow));

        // If `apply_link_lost` dropped the mutex between `machine.apply(LinkLost)` and
        // claiming `Pending`, the contending thread can claim the wake while `apply_link_lost`
        // also returns `DialNow`, causing a double dispatch.
        assert!(
            !(reconnector_dialed && renewal_claimed),
            "apply_link_lost and try_claim_renewal_wake must be mutually exclusive",
        );
        drop(renewal_guard);
    }
}
