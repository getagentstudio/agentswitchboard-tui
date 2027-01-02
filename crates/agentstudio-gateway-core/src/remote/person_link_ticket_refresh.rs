//! Keeping the gateway's workspace ticket fresh from Central (`sessions/DEL-23`): before the
//! ticket on the link expires, ask Central's Person-Link for a new one and present it on the
//! live connection (`RefreshWorkspaceTicket`), so reads never stop for an expiry. An asked-for
//! refresh (`SIGHUP`) or login wake does the same at once.
//!
//! The next ask is due `min(30 s, a quarter of what is left)` before the current ticket's
//! expiry, on the gateway's one injected clock; a fresh ticket that is already due waits
//! `RETRY_AFTER`. On `login-required`, renewal pauses under the shared `LoginPauseCoordinator`
//! (`60 s -> 120 s -> 240 s -> 300 s`), ignores denied-read pulses, preserves pause across
//! `Offline`, and resumes on one coalesced wake. Each line printed names the event, never the
//! ticket.

use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::{LinkClock, LinkInstant, instant_at_unix_ms};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use tokio::sync::mpsc;

use super::central_person_link::{CentralPersonLinkClient, IssuedWorkspaceTicket};
use super::login_pause::{
    BrokerDialPermit, LoginPauseCoordinator, LoginPauseStatus, PauseProbeDecision,
    RenewalWakeGuard, RenewalWakeOutcome,
};

/// The most a refresh is asked for before expiry.
pub const MAX_REFRESH_LEAD: Duration = Duration::from_secs(30);
/// How long after a failed ask the next one is made.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// When to ask for the ticket after one that expires at `expires_at_ms`: a quarter of what
/// is left before expiry, but never more than `MAX_REFRESH_LEAD`.
pub fn refresh_due_unix_ms(now_unix_ms: u64, expires_at_ms: u64) -> u64 {
    let remaining = expires_at_ms.saturating_sub(now_unix_ms);
    let lead = (remaining / 4).min(millis(MAX_REFRESH_LEAD));
    expires_at_ms.saturating_sub(lead)
}

/// When to ask again after Central issued a ticket that expires at `expires_at_ms`: its
/// refresh due time, or `RETRY_AFTER` from now when that is not in the future (a ticket that
/// expires at once, or this clock ahead of Central's), so an already-due ticket never makes
/// a hot loop.
pub fn next_refresh_due_unix_ms(now_unix_ms: u64, expires_at_ms: u64) -> u64 {
    let due_unix_ms = refresh_due_unix_ms(now_unix_ms, expires_at_ms);
    if due_unix_ms <= now_unix_ms {
        now_unix_ms.saturating_add(millis(RETRY_AFTER))
    } else {
        due_unix_ms
    }
}

/// What the gateway asks Central for each time: a ticket for this machine, for these
/// workspaces or, absent, every workspace the reader may read there.
#[derive(Clone, Debug)]
pub struct TicketScope {
    pub machine_id: workspace_ids::MachineId,
    pub workspace_ids: Option<Vec<workspace_ids::WorkspaceId>>,
}

/// Only answers on a previously admitted connection belong to renewal.
/// The first ticket on a dial belongs to the launcher or reconnector.
pub enum RenewalEvent {
    Offline,
    Online(ConnectionNumber),
    Answer(Result<(), agentstudio_link_wire::TicketRefusalReason>),
}

/// Distinguishes the gateway's primary link from secondary observation links
/// sharing the same `LoginPauseCoordinator` (`F1`, `F4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenewalRole {
    /// Main gateway link paired with `run_link_reconnector`. Owns
    /// `WakeDispatchState::Pending` renewal claims and tracks pause-entry
    /// `next_probe_at` deadlines for fallback probes (`F2`).
    Primary,
    /// Secondary observation link. Never claims `WakeDispatchState::Pending`
    /// (preventing reconnector wake theft and `ConnectionNumber(1)` collisions);
    /// resumes via `client.recoveries()` on the cached Person-Link socket.
    Observation,
}

pub struct RenewalLink {
    pub initial_connection: ConnectionNumber,
    pub login_pause: Arc<LoginPauseCoordinator>,
    pub role: RenewalRole,
    pub present: Box<dyn Fn(WorkspaceTicketBytes) + Send>,
    pub events: mpsc::UnboundedReceiver<RenewalEvent>,
}

struct Renewal {
    due: LinkInstant,
    issued: Option<IssuedWorkspaceTicket>,
    backoff: u64,
    current_connection: Option<ConnectionNumber>,
    outstanding: usize,
    refused: bool,
}

impl Renewal {
    fn is_online(&self) -> bool {
        self.current_connection.is_some()
    }

    fn answer(
        &mut self,
        event: RenewalEvent,
        clock: &dyn LinkClock,
        login_pause: &LoginPauseCoordinator,
    ) {
        match event {
            RenewalEvent::Offline => {
                // Preserve LoginPauseCoordinator across Offline so reconnect inherits the pause.
                self.current_connection = None;
                self.refused = false;
                self.outstanding = 0;
            }
            RenewalEvent::Online(connection) => {
                self.current_connection = Some(connection);
                self.refused = false;
                self.outstanding = 0;
                if let LoginPauseStatus::Paused { next_probe_at, .. } = login_pause.status() {
                    self.due = next_probe_at;
                }
            }
            RenewalEvent::Answer(result) => {
                // Control replies are ordered. A forced renewal can overtake
                // an unanswered presentation. Only the latest decides its retry.
                if self.outstanding == 0 {
                    return;
                }
                self.outstanding -= 1;
                self.refused = result.is_err();
                if self.outstanding != 0 {
                    return;
                }
                if matches!(
                    result,
                    Err(agentstudio_link_wire::TicketRefusalReason::AuthorityUnavailable)
                ) {
                    self.due = clock.now().after(Duration::from_secs(self.backoff));
                    self.backoff = (self.backoff * 2).min(15);
                    return;
                }
                if let Some(ticket) = &self.issued {
                    let due_ms =
                        next_refresh_due_unix_ms(clock.now_unix_ms(), ticket.expires_at_ms);
                    self.due = instant_at_unix_ms(clock, due_ms);
                }
            }
        }
        self.backoff = 1;
        self.issued = None;
    }
}

enum RenewalTrigger {
    Due,
    Forced,
    Wake(RenewalWakeGuard),
}

/// SIGHUP and login wakes ask Central immediately. Only a transient refusal can reuse a ticket.
pub fn keep_ticket_fresh<T: crate::ports::central_endpoint::CentralEndpointTarget>(
    client: Arc<CentralPersonLinkClient<T>>,
    diagnostics: Arc<dyn crate::ports::diagnostic_sink::DiagnosticSink>,
    clock: Arc<dyn LinkClock>,
    scope: TicketScope,
    first_expires_at_ms: u64,
    mut refresh_now: mpsc::Receiver<()>,
    mut link: RenewalLink,
) -> impl std::future::Future<Output = ()> {
    use crate::ports::diagnostic_sink::GatewayDiagnostic;
    let first_due_ms = refresh_due_unix_ms(clock.now_unix_ms(), first_expires_at_ms);
    let mut renewal = Renewal {
        due: instant_at_unix_ms(clock.as_ref(), first_due_ms),
        issued: None,
        backoff: 1,
        current_connection: Some(link.initial_connection),
        outstanding: 0,
        refused: false,
    };
    let mut asked_for = true;
    let mut recovered = client.recoveries();
    let mut wake_rx = link.login_pause.subscribe_wake();
    let mut pause_rx = link.login_pause.subscribe_pause();
    if link.role == RenewalRole::Primary
        && let LoginPauseStatus::Paused { next_probe_at, .. } = link.login_pause.status()
        && next_probe_at < renewal.due
    {
        renewal.due = next_probe_at;
    }
    let mut next_recovery = clock.now();
    async move {
        loop {
            let due = clock.sleep_until(renewal.due);
            let trigger = tokio::select! {
                biased;
                event = link.events.recv() => {
                    let Some(event) = event else { return };
                    if let RenewalEvent::Answer(Err(reason)) = &event {
                        diagnostics.emit(GatewayDiagnostic::RefreshRefused(format!("{reason:?}")));
                    }
                    renewal.answer(event, clock.as_ref(), &link.login_pause);
                    continue;
                }
                changed = wake_rx.changed(), if link.role == RenewalRole::Primary => {
                    if changed.is_err() {
                        return;
                    }
                    let _ = wake_rx.borrow_and_update();
                    let Some(connection) = renewal.current_connection else {
                        continue;
                    };
                    let Some(guard) = link.login_pause.try_claim_renewal_wake(connection) else {
                        continue;
                    };
                    RenewalTrigger::Wake(guard)
                }
                changed = pause_rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let _ = pause_rx.borrow_and_update();
                    if link.role == RenewalRole::Primary
                        && let LoginPauseStatus::Paused { next_probe_at, .. } =
                            link.login_pause.status()
                        && next_probe_at < renewal.due
                    {
                        renewal.due = next_probe_at;
                    }
                    continue;
                }
                result = async {
                    if clock.now() < next_recovery {
                        clock.sleep_until(next_recovery).await;
                    }
                    recovered.changed().await
                }, if renewal.is_online() && !link.login_pause.is_paused() => {
                    if result.is_err() {
                        return;
                    }
                    next_recovery = clock.now().after(RETRY_AFTER);
                    if renewal.refused && renewal.backoff == 1 {
                        continue;
                    }
                    RenewalTrigger::Forced
                }
                rang = refresh_now.recv(), if asked_for && renewal.is_online() => {
                    if rang.is_none() {
                        asked_for = false;
                        continue;
                    }
                    // A denied read must not bypass LoginPaused, race a pending presentation,
                    // restart transient backoff, or turn a permanent refusal into a retry.
                    if link.login_pause.is_paused() || renewal.outstanding > 0 || renewal.refused {
                        continue;
                    }
                    RenewalTrigger::Forced
                }
                () = due, if renewal.is_online() => RenewalTrigger::Due,
            };
            let forced = matches!(trigger, RenewalTrigger::Forced | RenewalTrigger::Wake(_));
            let wake_guard = match trigger {
                RenewalTrigger::Wake(guard) => Some(guard),
                RenewalTrigger::Due | RenewalTrigger::Forced => None,
            };
            let probe_guard = if wake_guard.is_none() {
                let mut probe_guard = None;
                let mut deferred_until = None;
                let mut went_offline = false;
                loop {
                    match link.login_pause.try_claim_paused_probe(clock.now()) {
                        PauseProbeDecision::Proceed => break,
                        PauseProbeDecision::DeferUntil(next_probe_at) => {
                            deferred_until = Some(next_probe_at);
                            break;
                        }
                        PauseProbeDecision::Claimed(guard) => {
                            probe_guard = Some(guard);
                            break;
                        }
                        PauseProbeDecision::AwaitInFlight(wait) => {
                            tokio::select! {
                                biased;
                                event = link.events.recv() => {
                                    let Some(event) = event else { return };
                                    let is_offline = matches!(event, RenewalEvent::Offline);
                                    if let RenewalEvent::Answer(Err(reason)) = &event {
                                        diagnostics.emit(GatewayDiagnostic::RefreshRefused(format!("{reason:?}")));
                                    }
                                    renewal.answer(event, clock.as_ref(), &link.login_pause);
                                    if is_offline {
                                        went_offline = true;
                                        break;
                                    }
                                }
                                () = wait => {}
                            }
                        }
                    }
                }
                if went_offline {
                    continue;
                }
                if let Some(next_probe_at) = deferred_until {
                    renewal.due = next_probe_at;
                    continue;
                }
                probe_guard
            } else {
                None
            };
            let expected_gen = probe_guard.as_ref().map(|guard| guard.generation());
            let permit = if let Some(guard) = &wake_guard {
                BrokerDialPermit::Wake(guard.attempt_id())
            } else if let Some(generation) = expected_gen {
                BrokerDialPermit::PausedProbe(generation)
            } else {
                BrokerDialPermit::Ordinary
            };
            let _probe_guard = probe_guard;
            let now = clock.now_unix_ms();
            if forced
                || renewal.outstanding > 0
                || renewal
                    .issued
                    .as_ref()
                    .is_none_or(|t| now >= t.expires_at_ms)
            {
                renewal.issued = None;
                let mut fetch = Box::pin(client.issue_machine_capability_ticket_with_permit(
                    scope.machine_id.clone(),
                    scope.workspace_ids.clone(),
                    permit,
                ));
                let fetch_outcome = loop {
                    tokio::select! {
                        biased;
                        event = link.events.recv() => {
                            let Some(event) = event else {
                                drop(wake_guard);
                                return;
                            };
                            let is_offline = matches!(event, RenewalEvent::Offline);
                            if let RenewalEvent::Answer(Err(reason)) = &event {
                                diagnostics.emit(GatewayDiagnostic::RefreshRefused(format!("{reason:?}")));
                            }
                            renewal.answer(event, clock.as_ref(), &link.login_pause);
                            if is_offline {
                                break None;
                            }
                        }
                        result = &mut fetch => break Some(result),
                    }
                };
                let Some(result) = fetch_outcome else {
                    drop(wake_guard);
                    continue;
                };
                match result {
                    Ok(ticket) if ticket.expires_at_ms > clock.now_unix_ms() => {
                        // If this call itself repaired the socket, this ticket is already fresh.
                        recovered.borrow_and_update();
                        if let Some(guard) = wake_guard {
                            guard.finish(RenewalWakeOutcome::Succeeded);
                        } else if link.login_pause.is_paused() {
                            link.login_pause.clear_pause_for_connection();
                        }
                        renewal.issued = Some(ticket);
                    }
                    Err(error) if error.is_login_pause_superseded() => {
                        renewal.due = match link.login_pause.status() {
                            LoginPauseStatus::Paused { next_probe_at, .. } => next_probe_at,
                            LoginPauseStatus::Active => clock.now().after(RETRY_AFTER),
                        };
                        continue;
                    }
                    Err(error) if error.is_login_required() => {
                        let marker_at_attempt = error.login_required_baseline().flatten();
                        let (_, due_at) = match wake_guard {
                            Some(guard) => {
                                guard.finish_login_required(clock.now(), marker_at_attempt)
                            }
                            None => link.login_pause.enter_or_advance_pause_from(
                                expected_gen,
                                clock.now(),
                                marker_at_attempt,
                            ),
                        };
                        recovered.borrow_and_update();
                        renewal.due = due_at;
                        if link.login_pause.take_entered_diagnostic() {
                            diagnostics.emit(GatewayDiagnostic::RefreshRefused(error.to_string()));
                        }
                        continue;
                    }
                    result => {
                        if let Some(guard) = wake_guard {
                            guard.finish(RenewalWakeOutcome::TransientFailure);
                        }
                        let reason = result.err().map_or_else(
                            || "ticket already expired".to_owned(),
                            |err| err.to_string(),
                        );
                        renewal.due = clock.now().after(RETRY_AFTER);
                        diagnostics.emit(GatewayDiagnostic::RefreshRefused(reason));
                        continue;
                    }
                }
            }
            let Some(ticket) = &renewal.issued else {
                continue;
            };
            // A missing answer cannot suppress the next ordinary renewal.
            let next_due_ms = next_refresh_due_unix_ms(clock.now_unix_ms(), ticket.expires_at_ms);
            renewal.due = instant_at_unix_ms(clock.as_ref(), next_due_ms);
            renewal.outstanding = renewal.outstanding.saturating_add(1);
            diagnostics.emit(GatewayDiagnostic::RefreshSent);
            (link.present)(ticket.ticket.clone());
        }
    }
}
