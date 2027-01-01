//! Coordinates `login-required` pauses and single coalesced wakes across a
//! gateway's online ticket renewal loop and its reconnect loop (`p1-login-stays`,
//! `R15`, `R16`).
//!
//! One coordinator holds the shared pause generation, exponential fallback
//! schedule (`60 s -> 120 s -> 240 s -> 300 s`), the marker UUID sampled right
//! before the failing mint call, and the shared wake-dispatch state binding a
//! live connection loss to any in-flight or already-dispatched renewal wake.
//! Everything here is pure in-memory coordination over the injected `LinkClock`
//! (no filesystem, OS calls, or wall clock — D175 / R18).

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

/// Identifies a single claimed renewal wake attempt so the broker provider can
/// record the exact moment an actual `mint.sock` RPC is dispatched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WakeAttemptId(u64);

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

/// Result of claiming the single fallback probe permitted per pause generation
/// when multiple renewal/reconnect loops share one `LoginPauseCoordinator`.
pub enum PauseProbeDecision {
    /// Coordinator is `Active`; proceed normally.
    Proceed,
    /// Coordinator is `Paused` and `next_probe_at` has not yet been reached.
    DeferUntil(LinkInstant),
    /// Another loop already holds the single fallback probe for this pause
    /// generation; wait outside the lock and re-check once it settles.
    AwaitInFlight(Pin<Box<OwnedNotified>>),
    /// Claimed the single fallback probe for this pause generation.
    Claimed(PauseProbeGuard),
}

/// RAII guard for a claimed paused fallback probe. Dropping without advancing
/// or clearing the pause releases the probe slot and wakes any waiting sibling.
pub struct PauseProbeGuard {
    coordinator: Arc<LoginPauseCoordinator>,
    generation: u64,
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
            }),
            pause_tx,
            wake_tx,
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LoginPauseState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Subscribes to pause transitions (`Some((generation, baseline))` while
    /// paused, `None` while active).
    pub fn subscribe_pause(&self) -> watch::Receiver<Option<(u64, Option<Uuid>)>> {
        self.pause_tx.subscribe()
    }

    /// Subscribes to the single coalesced wake channel shared by renewal and
    /// reconnect.
    pub fn subscribe_wake(&self) -> watch::Receiver<u64> {
        self.wake_tx.subscribe()
    }

    /// Current pause snapshot.
    pub fn status(&self) -> LoginPauseStatus {
        self.lock_state().status
    }

    /// Whether the gateway is currently in `LoginPaused`.
    pub fn is_paused(&self) -> bool {
        matches!(self.lock_state().status, LoginPauseStatus::Paused { .. })
    }

    /// Enters `LoginPaused` (`60 s`) from `Active`, or doubles the fallback
    /// delay (`120 s -> 240 s -> 300 s`) when already paused.
    ///
    /// Returns `(entered, next_probe_at)` where `entered` is `true` only on the
    /// `Active -> Paused` transition so transition diagnostics emit once.
    pub fn enter_or_advance_pause(
        &self,
        now: LinkInstant,
        marker_at_attempt: Option<Uuid>,
    ) -> (bool, LinkInstant) {
        let mut state = self.lock_state();
        self.enter_or_advance_pause_locked(&mut state, now, marker_at_attempt)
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
            // `mint.sock`. Restoring `Pending` and notifying `wake_tx` while online would spin
            // `keep_ticket_fresh` in a tight zero-delay loop; leaving `Idle` lets renewal wait
            // its 5 s retry delay while any subsequent `ConnectionLost` still dials immediately.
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
        self.coordinator
            .enter_or_advance_pause_locked(&mut state, now, marker_at_attempt)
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
#[path = "login_pause_hegel_test.rs"]
mod hegel_tests;
