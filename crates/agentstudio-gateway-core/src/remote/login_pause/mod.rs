//! Coordinates `login-required` pauses and single coalesced wakes across a
//! gateway's primary ticket renewal, observation renewals, and reconnect loop (`R15`, `R16`).
//! Pure in-memory coordination over `LinkClock` (no filesystem, OS calls, or wall clock — D175/R18).

use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_wire::ConnectionNumber;
use tokio::sync::{Notify, futures::OwnedNotified, watch};
use uuid::Uuid;

use super::gateway_reconnect_plan::{
    FIRST_REDIAL_BACKOFF, ReconnectAction, ReconnectEvent, ReconnectMachine, ReconnectState,
};

/// First safety-net fallback probe delay after entering `LoginPaused`.
pub const LOGIN_REQUIRED_FALLBACK_INITIAL: Duration = Duration::from_secs(60);
/// Cap on the safety-net fallback probe delay while `LoginPaused`.
pub const LOGIN_REQUIRED_FALLBACK_MAX: Duration = Duration::from_secs(300);

/// Identifies a claimed renewal wake attempt for the broker dispatch boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WakeAttemptId(u64);

/// Authorizes a single `CentralPersonLinkClient` dial inside `dial.lock()` (`F3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BrokerDialPermit {
    Ordinary,
    Wake(WakeAttemptId),
    PausedProbe(u64),
}

/// Outcome reported by `keep_ticket_fresh` when a claimed renewal wake finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenewalWakeOutcome {
    Succeeded,
    TransientFailure,
}

/// Shared pause status across online ticket renewal and reconnect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginPauseStatus {
    Active,
    Paused {
        generation: u64,
        backoff: Duration,
        next_probe_at: LinkInstant,
        baseline_marker: Option<Uuid>,
    },
}

/// Result of serialized `LoginPauseCoordinator::apply_link_lost`.
pub enum LinkLostStep {
    /// Wait outside the coordinator lock for the matching in-flight renewal
    /// wake to settle, then loop back and call `apply_link_lost` again.
    AwaitSettlement(Pin<Box<OwnedNotified>>),
    /// The loss has been applied to `ReconnectMachine` atomically.
    Action(ReconnectAction),
}

/// Result of claiming the single fallback probe per pause generation.
pub enum PauseProbeDecision {
    Proceed,
    DeferUntil(LinkInstant),
    AwaitInFlight(Pin<Box<OwnedNotified>>),
    Claimed(PauseProbeGuard),
}

/// RAII guard for a claimed paused fallback probe.
pub struct PauseProbeGuard {
    coordinator: Arc<LoginPauseCoordinator>,
    generation: u64,
}

impl PauseProbeGuard {
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

impl Drop for PauseProbeGuard {
    fn drop(&mut self) {
        let mut state = self.coordinator.lock_state();
        let matches = matches!(
            state.probe_in_flight,
            Some((generation, _)) if generation == self.generation
        );
        if matches && let Some((_, done)) = state.probe_in_flight.take() {
            done.notify_waiters();
        }
    }
}

enum WakeDispatchState {
    Idle,
    Pending {
        epoch: u64,
    },
    RenewalInFlight {
        epoch: u64,
        connection: ConnectionNumber,
        dispatched_to_broker: bool,
        done: Arc<Notify>,
    },
    RenewalDispatched {
        connection: ConnectionNumber,
        retry_after: Duration,
    },
}

struct LoginPauseState {
    status: LoginPauseStatus,
    next_generation: u64,
    wake_epoch: u64,
    dispatch: WakeDispatchState,
    probe_in_flight: Option<(u64, Arc<Notify>)>,
    entered_diagnostic_pending: bool,
}

/// One coordinator shared by a gateway's renewal loop, reconnect loop, broker
/// provider, wake watcher, and `SIGHUP` handler.
pub struct LoginPauseCoordinator {
    state: Mutex<LoginPauseState>,
    pause_tx: watch::Sender<Option<(u64, Option<Uuid>)>>,
    wake_tx: watch::Sender<u64>,
}

impl Default for LoginPauseCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginPauseCoordinator {
    pub fn new() -> Self {
        let (pause_tx, _) = watch::channel(None);
        let (wake_tx, _) = watch::channel(0_u64);
        Self {
            state: Mutex::new(LoginPauseState {
                status: LoginPauseStatus::Active,
                next_generation: 1,
                wake_epoch: 0,
                dispatch: WakeDispatchState::Idle,
                probe_in_flight: None,
                entered_diagnostic_pending: false,
            }),
            pause_tx,
            wake_tx,
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LoginPauseState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Subscribes to pause transitions (`Some((generation, baseline))` or `None`).
    pub fn subscribe_pause(&self) -> watch::Receiver<Option<(u64, Option<Uuid>)>> {
        self.pause_tx.subscribe()
    }

    /// Subscribes to the single coalesced wake channel shared by primary renewal and reconnect.
    pub fn subscribe_wake(&self) -> watch::Receiver<u64> {
        self.wake_tx.subscribe()
    }

    pub fn status(&self) -> LoginPauseStatus {
        self.lock_state().status
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.lock_state().status, LoginPauseStatus::Paused { .. })
    }

    pub fn pause_generation(&self) -> Option<u64> {
        match self.lock_state().status {
            LoginPauseStatus::Active => None,
            LoginPauseStatus::Paused { generation, .. } => Some(generation),
        }
    }

    /// Consumes the single-shot transition-diagnostic flag set on `Active -> Paused`.
    pub fn take_entered_diagnostic(&self) -> bool {
        let mut state = self.lock_state();
        std::mem::take(&mut state.entered_diagnostic_pending)
    }

    /// Enters `LoginPaused` (`60 s`) from `Active`, or doubles backoff up to `300 s`.
    pub fn enter_or_advance_pause(
        &self,
        now: LinkInstant,
        marker_at_attempt: Option<Uuid>,
    ) -> (bool, LinkInstant) {
        let mut state = self.lock_state();
        self.enter_or_advance_pause_locked(&mut state, now, marker_at_attempt)
    }

    /// Generation-checked pause transition (`F3`): enters/advances only if the
    /// coordinator is still at `expected_generation`; otherwise returns `(false, next_probe_at)`.
    pub fn enter_or_advance_pause_from(
        &self,
        expected_generation: Option<u64>,
        now: LinkInstant,
        marker_at_attempt: Option<Uuid>,
    ) -> (bool, LinkInstant) {
        let mut state = self.lock_state();
        self.enter_or_advance_pause_from_locked(
            &mut state,
            expected_generation,
            now,
            marker_at_attempt,
        )
    }

    fn enter_or_advance_pause_from_locked(
        &self,
        state: &mut LoginPauseState,
        expected_generation: Option<u64>,
        now: LinkInstant,
        marker_at_attempt: Option<Uuid>,
    ) -> (bool, LinkInstant) {
        match (expected_generation, state.status) {
            (None, LoginPauseStatus::Active) => {
                self.enter_or_advance_pause_locked(state, now, marker_at_attempt)
            }
            (Some(expected), LoginPauseStatus::Paused { generation, .. })
                if generation == expected =>
            {
                self.enter_or_advance_pause_locked(state, now, marker_at_attempt)
            }
            (_, LoginPauseStatus::Paused { next_probe_at, .. }) => (false, next_probe_at),
            // A stale PausedProbe(g) whose pause was already cleared to Active must never
            // re-pause the coordinator, discard Pending wakes, or emit a false diagnostic (F8).
            (Some(_), LoginPauseStatus::Active) => (false, now),
        }
    }

    fn enter_or_advance_pause_locked(
        &self,
        state: &mut LoginPauseState,
        now: LinkInstant,
        marker_at_attempt: Option<Uuid>,
    ) -> (bool, LinkInstant) {
        let (entered, backoff) = match state.status {
            LoginPauseStatus::Active => (true, LOGIN_REQUIRED_FALLBACK_INITIAL),
            LoginPauseStatus::Paused { backoff, .. } => (
                false,
                backoff.saturating_mul(2).min(LOGIN_REQUIRED_FALLBACK_MAX),
            ),
        };
        if entered {
            state.entered_diagnostic_pending = true;
        }
        let generation = state.next_generation;
        state.next_generation = state.next_generation.saturating_add(1);
        let next_probe_at = now.after(backoff);
        state.status = LoginPauseStatus::Paused {
            generation,
            backoff,
            next_probe_at,
            baseline_marker: marker_at_attempt,
        };
        let old = std::mem::replace(&mut state.dispatch, WakeDispatchState::Idle);
        if let WakeDispatchState::RenewalInFlight { done, .. } = old {
            done.notify_waiters();
        }
        if let Some((_, done)) = state.probe_in_flight.take() {
            done.notify_waiters();
        }
        self.pause_tx
            .send_replace(Some((generation, marker_at_attempt)));
        (entered, next_probe_at)
    }

    /// Claims the single fallback probe permitted for the current pause
    /// generation when `now >= next_probe_at`. Sibling loops sharing this
    /// coordinator either defer to `next_probe_at` or await the active probe's
    /// settlement outside the lock so one fallback tick dispatches at most one
    /// broker call and steps backoff at most once.
    pub fn try_claim_paused_probe(self: &Arc<Self>, now: LinkInstant) -> PauseProbeDecision {
        let mut state = self.lock_state();
        let LoginPauseStatus::Paused {
            generation,
            next_probe_at,
            ..
        } = state.status
        else {
            return PauseProbeDecision::Proceed;
        };
        if !now.has_reached(next_probe_at) {
            return PauseProbeDecision::DeferUntil(next_probe_at);
        }
        if let Some((in_flight_gen, done)) = &state.probe_in_flight
            && *in_flight_gen == generation
        {
            let mut wait = Box::pin(Arc::clone(done).notified_owned());
            wait.as_mut().enable();
            return PauseProbeDecision::AwaitInFlight(wait);
        }
        let done = Arc::new(Notify::new());
        state.probe_in_flight = Some((generation, done));
        PauseProbeDecision::Claimed(PauseProbeGuard {
            coordinator: Arc::clone(self),
            generation,
        })
    }

    /// Clears any pause, arms one pending wake epoch, and notifies subscribers
    /// exactly once.
    pub fn wake_now(&self) -> u64 {
        let mut state = self.lock_state();
        self.raise_wake_locked(&mut state)
    }

    /// Wakes only if the coordinator is still paused at `generation`.
    pub fn wake_for_generation(&self, generation: u64) -> Option<u64> {
        let mut state = self.lock_state();
        match state.status {
            LoginPauseStatus::Paused {
                generation: current,
                ..
            } if current == generation => Some(self.raise_wake_locked(&mut state)),
            LoginPauseStatus::Active | LoginPauseStatus::Paused { .. } => None,
        }
    }

    fn raise_wake_locked(&self, state: &mut LoginPauseState) -> u64 {
        state.status = LoginPauseStatus::Active;
        state.wake_epoch = state.wake_epoch.wrapping_add(1);
        let epoch = state.wake_epoch;
        let old = std::mem::replace(&mut state.dispatch, WakeDispatchState::Pending { epoch });
        if let WakeDispatchState::RenewalInFlight { done, .. } = old {
            done.notify_waiters();
        }
        if let Some((_, done)) = state.probe_in_flight.take() {
            done.notify_waiters();
        }
        self.pause_tx.send_replace(None);
        self.wake_tx.send_replace(epoch);
        epoch
    }

    /// Atomically claims a pending wake for the online renewal loop on
    /// `connection`. Returns `None` if no wake is pending or another loop
    /// already claimed it.
    pub fn try_claim_renewal_wake(
        self: &Arc<Self>,
        connection: ConnectionNumber,
    ) -> Option<RenewalWakeGuard> {
        let mut state = self.lock_state();
        let WakeDispatchState::Pending { epoch } = state.dispatch else {
            return None;
        };
        let done = Arc::new(Notify::new());
        state.dispatch = WakeDispatchState::RenewalInFlight {
            epoch,
            connection,
            dispatched_to_broker: false,
            done,
        };
        Some(RenewalWakeGuard {
            coordinator: Arc::clone(self),
            epoch,
            connection,
            settled: false,
        })
    }

    /// Marks the active in-flight renewal wake as having reached the actual
    /// broker-dispatch boundary (`SignedRouterBrokerProvider::acquire` right
    /// before dialing `mint.sock`).
    pub fn mark_renewal_wake_dispatched(&self, id: WakeAttemptId) {
        let mut state = self.lock_state();
        if let WakeDispatchState::RenewalInFlight {
            epoch,
            dispatched_to_broker,
            ..
        } = &mut state.dispatch
            && *epoch == id.0
        {
            *dispatched_to_broker = true;
        }
    }

    fn settle_renewal_wake(
        &self,
        expected_epoch: u64,
        expected_connection: ConnectionNumber,
        outcome: Option<RenewalWakeOutcome>,
    ) {
        let mut state = self.lock_state();
        let matches_flight = matches!(
            state.dispatch,
            WakeDispatchState::RenewalInFlight {
                epoch,
                connection,
                ..
            } if epoch == expected_epoch && connection == expected_connection
        );
        if !matches_flight {
            return;
        }
        let WakeDispatchState::RenewalInFlight {
            epoch,
            connection,
            dispatched_to_broker,
            done,
        } = std::mem::replace(&mut state.dispatch, WakeDispatchState::Idle)
        else {
            return;
        };
        match (dispatched_to_broker, outcome) {
            (_, Some(RenewalWakeOutcome::Succeeded)) => {
                state.status = LoginPauseStatus::Active;
                self.pause_tx.send_replace(None);
            }
            (false, None) => {
                state.dispatch = WakeDispatchState::Pending { epoch };
                // Re-notify wake_tx so a reconnector that already observed `epoch` while
                // Connected still wakes if it transitions without awaiting `done`.
                self.wake_tx.send_replace(epoch);
            }
            (true, None | Some(RenewalWakeOutcome::TransientFailure)) => {
                state.dispatch = WakeDispatchState::RenewalDispatched {
                    connection,
                    retry_after: FIRST_REDIAL_BACKOFF,
                };
            }
            // Deliberate choice (N1): an undispatched `TransientFailure` occurs when a reused
            // cached Person-Link socket returns a non-socket-ending refusal without dialing
            // `mint.sock`. Restoring `Pending` with the cancel arm's extra `wake_tx` notify would
            // spin the claiming primary loop immediately; leaving `Idle` lets the claiming loop
            // wait its 5 s retry delay while any subsequent `ConnectionLost` still dials at once.
            (false, Some(RenewalWakeOutcome::TransientFailure)) => {}
        }
        done.notify_waiters();
    }

    /// Serialized loss handoff: inspects pause/dispatch state, applies the
    /// synchronous `ReconnectMachine` transition, and claims any `Pending` wake
    /// inside ONE critical section so `try_claim_renewal_wake` cannot race
    /// between inspection and claim.
    pub fn apply_link_lost(
        &self,
        machine: &mut ReconnectMachine,
        lost: ConnectionNumber,
        now: LinkInstant,
    ) -> LinkLostStep {
        let mut state = self.lock_state();
        if let LoginPauseStatus::Paused { next_probe_at, .. } = state.status {
            let delay =
                Duration::from_millis(next_probe_at.as_millis().saturating_sub(now.as_millis()));
            let action = machine.apply(ReconnectEvent::LinkLostWhilePaused {
                connection: lost,
                delay,
            });
            return LinkLostStep::Action(action);
        }
        if let WakeDispatchState::RenewalInFlight {
            connection, done, ..
        } = &state.dispatch
            && *connection == lost
            && matches!(
                machine.state(),
                ReconnectState::Connected { connection: current } if current == lost
            )
        {
            let mut wait = Box::pin(Arc::clone(done).notified_owned());
            wait.as_mut().enable();
            return LinkLostStep::AwaitSettlement(wait);
        }
        if let WakeDispatchState::RenewalDispatched {
            connection,
            retry_after,
            ..
        } = state.dispatch
            && connection == lost
        {
            let action = machine.apply(ReconnectEvent::LinkLostWhilePaused {
                connection: lost,
                delay: retry_after,
            });
            if action != ReconnectAction::Idle {
                state.dispatch = WakeDispatchState::Idle;
            }
            return LinkLostStep::Action(action);
        }
        let action = machine.apply(ReconnectEvent::LinkLost(lost));
        if matches!(
            action,
            ReconnectAction::DialNow | ReconnectAction::PresentTicketNow
        ) && matches!(state.dispatch, WakeDispatchState::Pending { .. })
        {
            state.dispatch = WakeDispatchState::Idle;
        }
        LinkLostStep::Action(action)
    }

    /// Atomically claims a pending wake for the reconnect loop when the machine
    /// is `Disconnected` or `AwaitingTicket`.
    pub fn apply_reconnector_wake(&self, machine: &mut ReconnectMachine) -> ReconnectAction {
        let mut state = self.lock_state();
        if matches!(state.dispatch, WakeDispatchState::Pending { .. })
            && matches!(
                machine.state(),
                ReconnectState::Disconnected { .. } | ReconnectState::AwaitingTicket { .. }
            )
        {
            state.dispatch = WakeDispatchState::Idle;
            machine.apply(ReconnectEvent::WakeImmediate)
        } else {
            ReconnectAction::Idle
        }
    }

    /// Clears `Paused -> Active` and any stale dispatch state once a connection
    /// is admitted or a fresh Central ticket has been issued.
    pub fn clear_pause_for_connection(&self) {
        let mut state = self.lock_state();
        state.status = LoginPauseStatus::Active;
        let old = std::mem::replace(&mut state.dispatch, WakeDispatchState::Idle);
        if let WakeDispatchState::RenewalInFlight { done, .. } = old {
            done.notify_waiters();
        }
        if let Some((_, done)) = state.probe_in_flight.take() {
            done.notify_waiters();
        }
        self.pause_tx.send_replace(None);
    }
}

/// RAII guard for a renewal wake claimed via `try_claim_renewal_wake`.
/// Dropping without calling `finish` settles the attempt as cancelled so
/// `Offline` cancellation either restores `Pending` (pre-dispatch) or records
/// `RenewalDispatched` (post-dispatch) and wakes any awaiting `apply_link_lost`.
pub struct RenewalWakeGuard {
    coordinator: Arc<LoginPauseCoordinator>,
    epoch: u64,
    connection: ConnectionNumber,
    settled: bool,
}

impl RenewalWakeGuard {
    pub const fn attempt_id(&self) -> WakeAttemptId {
        WakeAttemptId(self.epoch)
    }

    pub fn finish(mut self, outcome: RenewalWakeOutcome) {
        self.settled = true;
        self.coordinator
            .settle_renewal_wake(self.epoch, self.connection, Some(outcome));
    }

    /// Atomically enters/advances `LoginPaused`, clears `RenewalInFlight`, and
    /// notifies any awaiting `apply_link_lost` under one lock so `apply_link_lost`
    /// can never observe `Active + Idle` between settlement and pause entry.
    pub fn finish_login_required(
        mut self,
        now: LinkInstant,
        marker_at_attempt: Option<Uuid>,
    ) -> (bool, LinkInstant) {
        self.settled = true;
        let mut state = self.coordinator.lock_state();
        self.coordinator.enter_or_advance_pause_from_locked(
            &mut state,
            None,
            now,
            marker_at_attempt,
        )
    }
}

impl Drop for RenewalWakeGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.coordinator
                .settle_renewal_wake(self.epoch, self.connection, None);
        }
    }
}

#[cfg(test)]
#[path = "login_pause_test.rs"]
mod tests;

#[cfg(test)]
#[path = "login_pause_oracle_test.rs"]
mod oracle;

#[cfg(test)]
#[path = "login_pause_hegel_test.rs"]
mod hegel_tests;
