//! C11: Independent in-memory reference model oracle (zero shared transition
//! code with `LoginPauseCoordinator` or `ReconnectMachine`) + Hegel campaign.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_wire::ConnectionNumber;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{TestCase, generators as gs};
use uuid::Uuid;

use super::{
    LinkLostStep, LoginPauseCoordinator, LoginPauseStatus, RenewalWakeGuard, RenewalWakeOutcome,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OracleLink {
    Connected(u64),
    Disconnected(u64, usize),
    AwaitingTicket(u64, u64, usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OraclePause(u64, usize, u64, Option<Uuid>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OracleDispatch {
    Idle,
    Pending(u64),
    InFlight(u64, u64, bool),
    DispatchedRetry(u64),
}

struct Oracle {
    link: OracleLink,
    pause: Option<OraclePause>,
    next_gen: u64,
    wake_epoch: u64,
    dispatch: OracleDispatch,
    marker_on_disk: Option<Uuid>,
    now_ms: u64,
}

impl Oracle {
    fn new(first_conn: u64, start_ms: u64) -> Self {
        Self {
            link: OracleLink::Connected(first_conn),
            pause: None,
            next_gen: 1,
            wake_epoch: 0,
            dispatch: OracleDispatch::Idle,
            marker_on_disk: None,
            now_ms: start_ms,
        }
    }

    fn reconnect_delay(step: usize) -> Duration {
        Duration::from_secs([1, 2, 4, 8, 16, 30][step.min(5)])
    }

    fn pause_delay(step: usize) -> Duration {
        Duration::from_secs([60, 120, 240, 300][step.min(3)])
    }

    fn expected_status(&self) -> LoginPauseStatus {
        match self.pause {
            None => LoginPauseStatus::Active,
            Some(OraclePause(generation, step, due_ms, baseline_marker)) => {
                LoginPauseStatus::Paused {
                    generation,
                    backoff: Self::pause_delay(step),
                    next_probe_at: LinkInstant::from_millis(due_ms),
                    baseline_marker,
                }
            }
        }
    }

    fn expected_reconnect_state(&self) -> ReconnectState {
        match self.link {
            OracleLink::Connected(c) => ReconnectState::Connected {
                connection: ConnectionNumber(c),
            },
            OracleLink::Disconnected(last_lost, fail_step) => ReconnectState::Disconnected {
                last_lost: ConnectionNumber(last_lost),
                backoff: Self::reconnect_delay(fail_step),
            },
            OracleLink::AwaitingTicket(conn, last_lost, fail_step) => {
                ReconnectState::AwaitingTicket {
                    connection: ConnectionNumber(conn),
                    last_lost: ConnectionNumber(last_lost),
                    backoff: Self::reconnect_delay(fail_step),
                }
            }
        }
    }

    fn latest_conn(&self) -> u64 {
        match self.link {
            OracleLink::Connected(c)
            | OracleLink::Disconnected(c, _)
            | OracleLink::AwaitingTicket(c, _, _) => c,
        }
    }

    fn apply_login_required(&mut self, baseline: Option<Uuid>) -> (bool, u64, usize) {
        let (entered, step) = match self.pause {
            None => (true, 0),
            Some(OraclePause(_, prev, _, _)) => (false, (prev + 1).min(3)),
        };
        let due_ms = self
            .now_ms
            .saturating_add(u64::try_from(Self::pause_delay(step).as_millis()).unwrap());
        let generation = self.next_gen;
        self.next_gen = self.next_gen.saturating_add(1);
        self.pause = Some(OraclePause(generation, step, due_ms, baseline));
        self.dispatch = OracleDispatch::Idle;
        (entered, due_ms, step)
    }
}

struct PauseCampaign {
    coordinator: Arc<LoginPauseCoordinator>,
    machine: ReconnectMachine,
    active_guard: Option<RenewalWakeGuard>,
    oracle: Oracle,
    reach: Rc<RefCell<ReachTracker>>,
}

const REQUIRED_BRANCHES: [&str; 22] = [
    "pause/enter_60",
    "pause/advance_120",
    "pause/advance_240",
    "pause/advance_300",
    "wake/sighup",
    "wake/marker_changed",
    "wake/marker_unchanged_no_false_wake",
    "wake/stale_gen_ignored",
    "renewal/claim_pending",
    "renewal/claim_none",
    "renewal/dispatch_marked",
    "renewal/cancel_pre_dispatch_restores_pending",
    "renewal/cancel_post_dispatch_sets_retry",
    "renewal/transient_post_dispatch_sets_retry",
    "renewal/succeeded_clears",
    "loss/while_paused_connected",
    "loss/while_paused_awaiting",
    "loss/awaits_in_flight_renewal",
    "loss/consumes_dispatched_retry",
    "loss/consumes_pending_dial_now",
    "loss/preserves_pending_on_wait_or_stale",
    "reconnector/wake_dispatches",
];

impl PauseCampaign {
    fn mark(&self, branch: &'static str) {
        self.reach.borrow_mut().mark(branch);
    }

    fn draw_conn(&self, case: &TestCase) -> u64 {
        let latest = self.oracle.latest_conn();
        match case.draw(gs::integers::<u8>().max_value(3)) {
            0 | 1 => latest,
            2 => latest.saturating_add(1),
            _ => latest.saturating_sub(1),
        }
    }

    fn assert_action(step: LinkLostStep, expected: ReconnectAction) {
        match step {
            LinkLostStep::Action(got) => assert_eq!(got, expected),
            LinkLostStep::AwaitSettlement(_) => {
                panic!("expected {expected:?}, got AwaitSettlement")
            }
        }
    }

    fn oracle_lose_with_delay(
        &mut self,
        lost: u64,
        delay: Duration,
    ) -> (ReconnectAction, Option<bool>) {
        match self.oracle.link {
            OracleLink::Connected(c) if c == lost => {
                self.oracle.link = OracleLink::Disconnected(lost, 0);
                (ReconnectAction::WaitBackoff(delay), Some(true))
            }
            OracleLink::AwaitingTicket(conn, _, fail_step) if conn == lost => {
                self.oracle.link = OracleLink::Disconnected(lost, fail_step);
                (ReconnectAction::WaitBackoff(delay), Some(false))
            }
            _ => (ReconnectAction::Idle, None),
        }
    }
}

#[hegel::state_machine]
impl PauseCampaign {
    #[invariant(always_run)]
    fn matches_independent_oracle(&self, _case: TestCase) {
        assert_eq!(self.coordinator.status(), self.oracle.expected_status());
        assert_eq!(self.machine.state(), self.oracle.expected_reconnect_state());
        let expected_watch = self
            .oracle
            .pause
            .map(|OraclePause(gen_id, _, _, baseline)| (gen_id, baseline));
        assert_eq!(*self.coordinator.subscribe_pause().borrow(), expected_watch);
        if self.oracle.pause.is_some() {
            assert_eq!(self.oracle.dispatch, OracleDispatch::Idle);
        }
    }

    #[rule]
    fn advance_clock(&mut self, case: TestCase) {
        let delta_ms = case.draw(gs::integers::<u64>().max_value(400_000));
        self.oracle.now_ms = self.oracle.now_ms.saturating_add(delta_ms);
    }

    #[rule]
    fn write_marker(&mut self, case: TestCase) {
        let tag = case.draw(gs::integers::<u8>().max_value(4));
        self.oracle.marker_on_disk = if tag == 0 { None } else { Some(marker(tag)) };
    }

    #[rule]
    fn enter_or_advance_login_required(&mut self, case: TestCase) {
        let baseline = match case.draw(gs::integers::<u8>().max_value(2)) {
            0 => self.oracle.marker_on_disk,
            1 => None,
            _ => Some(marker(
                case.draw(gs::integers::<u8>().min_value(1).max_value(4)),
            )),
        };
        let now = LinkInstant::from_millis(self.oracle.now_ms);
        let (entered, due_at) = self.coordinator.enter_or_advance_pause(now, baseline);
        let (want_entered, want_due_ms, next_step) = self.oracle.apply_login_required(baseline);
        assert_eq!(entered, want_entered);
        assert_eq!(due_at, LinkInstant::from_millis(want_due_ms));
        match next_step {
            0 => self.mark("pause/enter_60"),
            1 => self.mark("pause/advance_120"),
            2 => self.mark("pause/advance_240"),
            _ => self.mark("pause/advance_300"),
        }
    }

    #[rule]
    fn watcher_observes_marker(&mut self, case: TestCase) {
        let Some(OraclePause(generation, _, _, baseline)) = self.oracle.pause else {
            let stale_gen = case.draw(gs::integers::<u64>().max_value(10));
            assert_eq!(self.coordinator.wake_for_generation(stale_gen), None);
            self.mark("wake/stale_gen_ignored");
            return;
        };
        if case.draw(gs::booleans()) && generation > 1 {
            assert_eq!(self.coordinator.wake_for_generation(generation - 1), None);
            self.mark("wake/stale_gen_ignored");
            return;
        }
        if self.oracle.marker_on_disk != baseline {
            let got = self.coordinator.wake_for_generation(generation);
            self.oracle.pause = None;
            self.oracle.wake_epoch = self.oracle.wake_epoch.wrapping_add(1);
            self.oracle.dispatch = OracleDispatch::Pending(self.oracle.wake_epoch);
            assert_eq!(got, Some(self.oracle.wake_epoch));
            self.mark("wake/marker_changed");
        } else {
            assert!(self.coordinator.is_paused());
            self.mark("wake/marker_unchanged_no_false_wake");
        }
    }

    #[rule]
    fn sighup_wake(&mut self, _case: TestCase) {
        let got = self.coordinator.wake_now();
        self.oracle.pause = None;
        self.oracle.wake_epoch = self.oracle.wake_epoch.wrapping_add(1);
        self.oracle.dispatch = OracleDispatch::Pending(self.oracle.wake_epoch);
        assert_eq!(got, self.oracle.wake_epoch);
        self.mark("wake/sighup");
    }

    #[rule]
    fn claim_renewal_wake(&mut self, case: TestCase) {
        let conn = match self.oracle.link {
            OracleLink::Connected(c) => c,
            _ => self.draw_conn(&case),
        };
        let got = self
            .coordinator
            .try_claim_renewal_wake(ConnectionNumber(conn));
        if let OracleDispatch::Pending(epoch) = self.oracle.dispatch {
            let guard = got.expect("pending wake must be claimable");
            assert_eq!(guard.attempt_id().0, epoch);
            self.oracle.dispatch = OracleDispatch::InFlight(epoch, conn, false);
            self.active_guard = Some(guard);
            self.mark("renewal/claim_pending");
        } else {
            assert!(got.is_none());
            self.mark("renewal/claim_none");
        }
    }

    #[rule]
    fn mark_broker_dispatched(&mut self, case: TestCase) {
        case.assume(
            self.active_guard.is_some()
                && matches!(self.oracle.dispatch, OracleDispatch::InFlight(_, _, false)),
        );
        let Some(guard) = &self.active_guard else {
            return;
        };
        let id = guard.attempt_id();
        self.coordinator.mark_renewal_wake_dispatched(id);
        if let OracleDispatch::InFlight(epoch, _, dispatched) = &mut self.oracle.dispatch
            && *epoch == id.0
        {
            *dispatched = true;
            self.mark("renewal/dispatch_marked");
        }
    }

    #[rule]
    fn settle_renewal_wake(&mut self, case: TestCase) {
        case.assume(self.active_guard.is_some());
        let mode = case.draw(gs::integers::<u8>().max_value(3));
        let Some(guard) = self.active_guard.take() else {
            return;
        };
        let id = guard.attempt_id().0;
        let matching = match self.oracle.dispatch {
            OracleDispatch::InFlight(epoch, conn, dispatched) if epoch == id => {
                Some((conn, dispatched))
            }
            _ => None,
        };
        match mode {
            0 => {
                drop(guard);
                if let Some((conn, dispatched)) = matching {
                    if !dispatched {
                        self.oracle.dispatch = OracleDispatch::Pending(id);
                        self.mark("renewal/cancel_pre_dispatch_restores_pending");
                    } else {
                        self.oracle.dispatch = OracleDispatch::DispatchedRetry(conn);
                        self.mark("renewal/cancel_post_dispatch_sets_retry");
                    }
                }
            }
            1 => {
                guard.finish(RenewalWakeOutcome::Succeeded);
                if matching.is_some() {
                    self.oracle.pause = None;
                    self.oracle.dispatch = OracleDispatch::Idle;
                    self.mark("renewal/succeeded_clears");
                }
            }
            2 => {
                guard.finish(RenewalWakeOutcome::TransientFailure);
                if let Some((conn, dispatched)) = matching {
                    if dispatched {
                        self.oracle.dispatch = OracleDispatch::DispatchedRetry(conn);
                        self.mark("renewal/transient_post_dispatch_sets_retry");
                    } else {
                        self.oracle.dispatch = OracleDispatch::Idle;
                    }
                }
            }
            _ => {
                let now = LinkInstant::from_millis(self.oracle.now_ms);
                let baseline = self.oracle.marker_on_disk;
                let (entered, due_at) = guard.finish_login_required(now, baseline);
                let (want_entered, want_due_ms, _) = self.oracle.apply_login_required(baseline);
                assert_eq!(entered, want_entered);
                assert_eq!(due_at, LinkInstant::from_millis(want_due_ms));
            }
        }
    }

    #[rule]
    fn apply_connection_lost(&mut self, case: TestCase) {
        let lost = self.draw_conn(&case);
        let now = LinkInstant::from_millis(self.oracle.now_ms);
        let step = self
            .coordinator
            .apply_link_lost(&mut self.machine, ConnectionNumber(lost), now);

        if let Some(OraclePause(_, _, due_ms, _)) = self.oracle.pause {
            let remaining = Duration::from_millis(due_ms.saturating_sub(self.oracle.now_ms));
            let (expected, kind) = self.oracle_lose_with_delay(lost, remaining);
            if let Some(was_connected) = kind {
                self.mark(if was_connected {
                    "loss/while_paused_connected"
                } else {
                    "loss/while_paused_awaiting"
                });
            }
            Self::assert_action(step, expected);
            return;
        }
        if let OracleDispatch::InFlight(_, conn, _) = self.oracle.dispatch
            && conn == lost
            && matches!(self.oracle.link, OracleLink::Connected(c) if c == lost)
        {
            assert!(matches!(step, LinkLostStep::AwaitSettlement(_)));
            self.mark("loss/awaits_in_flight_renewal");
            return;
        }
        if let OracleDispatch::DispatchedRetry(conn) = self.oracle.dispatch
            && conn == lost
        {
            let (expected, kind) = self.oracle_lose_with_delay(lost, FIRST_REDIAL_BACKOFF);
            if kind.is_some() {
                self.oracle.dispatch = OracleDispatch::Idle;
                self.mark("loss/consumes_dispatched_retry");
            }
            Self::assert_action(step, expected);
            return;
        }
        let expected = match self.oracle.link {
            OracleLink::Connected(c) if c == lost => {
                self.oracle.link = OracleLink::Disconnected(lost, 0);
                if matches!(self.oracle.dispatch, OracleDispatch::Pending(_)) {
                    self.oracle.dispatch = OracleDispatch::Idle;
                    self.mark("loss/consumes_pending_dial_now");
                }
                ReconnectAction::DialNow
            }
            OracleLink::AwaitingTicket(conn, _, fail_step) if conn == lost => {
                let delay = Oracle::reconnect_delay(fail_step);
                self.oracle.link = OracleLink::Disconnected(lost, (fail_step + 1).min(5));
                if matches!(self.oracle.dispatch, OracleDispatch::Pending(_)) {
                    self.mark("loss/preserves_pending_on_wait_or_stale");
                }
                ReconnectAction::WaitBackoff(delay)
            }
            _ => {
                if matches!(self.oracle.dispatch, OracleDispatch::Pending(_)) {
                    self.mark("loss/preserves_pending_on_wait_or_stale");
                }
                ReconnectAction::Idle
            }
        };
        Self::assert_action(step, expected);
    }

    #[rule]
    fn apply_reconnector_wake(&mut self, _case: TestCase) {
        let got = self.coordinator.apply_reconnector_wake(&mut self.machine);
        let expected = if matches!(self.oracle.dispatch, OracleDispatch::Pending(_)) {
            match &mut self.oracle.link {
                OracleLink::Disconnected(_, fail_step) => {
                    self.oracle.dispatch = OracleDispatch::Idle;
                    *fail_step = 0;
                    self.mark("reconnector/wake_dispatches");
                    ReconnectAction::DialNow
                }
                OracleLink::AwaitingTicket(_, _, fail_step) => {
                    self.oracle.dispatch = OracleDispatch::Idle;
                    *fail_step = 0;
                    self.mark("reconnector/wake_dispatches");
                    ReconnectAction::PresentTicketNow
                }
                OracleLink::Connected(_) => ReconnectAction::Idle,
            }
        } else {
            ReconnectAction::Idle
        };
        assert_eq!(got, expected);
    }

    #[rule]
    fn step_reconnect_lifecycle(&mut self, case: TestCase) {
        match case.draw(gs::integers::<u8>().max_value(2)) {
            0 => {
                let next = self.oracle.latest_conn().saturating_add(1);
                let got = self
                    .machine
                    .apply(ReconnectEvent::DialSucceeded(ConnectionNumber(next)));
                if let OracleLink::Disconnected(last_lost, fail_step) = self.oracle.link
                    && next > last_lost
                {
                    self.oracle.link = OracleLink::AwaitingTicket(next, last_lost, fail_step);
                }
                assert_eq!(got, ReconnectAction::Idle);
            }
            1 => {
                let conn = self.oracle.latest_conn();
                let got = self
                    .machine
                    .apply(ReconnectEvent::TicketAccepted(ConnectionNumber(conn)));
                if let OracleLink::AwaitingTicket(awaiting, _, _) = self.oracle.link
                    && awaiting == conn
                {
                    self.oracle.link = OracleLink::Connected(conn);
                    self.coordinator.clear_pause_for_connection();
                    self.oracle.pause = None;
                    self.oracle.dispatch = OracleDispatch::Idle;
                }
                assert_eq!(got, ReconnectAction::Idle);
            }
            _ => {
                let got = self.machine.apply(ReconnectEvent::DialFailed);
                let expected = match &mut self.oracle.link {
                    OracleLink::Disconnected(_, fail_step) => {
                        let delay = Oracle::reconnect_delay(*fail_step);
                        *fail_step = (*fail_step + 1).min(5);
                        ReconnectAction::WaitBackoff(delay)
                    }
                    _ => ReconnectAction::Idle,
                };
                assert_eq!(got, expected);
            }
        }
    }
}

#[test]
fn hegel_login_pause_coordinator_and_reconnect_oracle() {
    let reach = Rc::new(RefCell::new(ReachTracker::new(&REQUIRED_BRANCHES)));
    hegel::Hegel::new(|case| {
        let first_conn = case.draw(gs::integers::<u64>().max_value(u64::MAX - 100));
        let start_ms = case.draw(gs::integers::<u64>().max_value(u64::MAX / 2));
        let campaign = PauseCampaign {
            coordinator: Arc::new(LoginPauseCoordinator::new()),
            machine: ReconnectMachine::connected(ConnectionNumber(first_conn)),
            active_guard: None,
            oracle: Oracle::new(first_conn, start_ms),
            reach: reach.clone(),
        };
        hegel::stateful::machine(campaign).steps(50).run(case);
    })
    .settings(campaign_settings("login pause coordinator", 1000))
    .run();
    eprintln!("{reach:?}");
    reach.borrow().assert_all_reached();
}
