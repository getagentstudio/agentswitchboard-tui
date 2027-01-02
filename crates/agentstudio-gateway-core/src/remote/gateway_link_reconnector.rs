//! One retry loop per running gateway. The link owns connection numbers and checks each
//! introduction. Only an accepted ticket ends recovery. On `login-required`, retry pacing
//! defers to the shared `LoginPauseCoordinator` so online renewal and reconnect share one
//! pause schedule and one coalesced wake.

use std::sync::Arc;
use std::time::Duration;

use crate::ports::{
    central_endpoint::CentralEndpointTarget,
    diagnostic_sink::{DiagnosticSink, GatewayDiagnostic},
    link_dialer::LinkDialer,
};
use agentstudio_link_core::{GatewayCommand, LinkClock, LinkInstant};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use tokio::sync::{mpsc, watch};
use workspace_capability_ticket::MachineId;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};
use super::gateway_reconnect_plan::{
    ReconnectAction, ReconnectEvent, ReconnectMachine, ReconnectState,
};
use super::login_pause::{
    BrokerDialPermit, LinkLostStep, LoginPauseCoordinator, LoginPauseStatus, PauseProbeDecision,
    PauseProbeGuard,
};
use super::person_link_ticket_refresh::TicketScope;

pub const TICKET_ANSWER_LIMIT: Duration = Duration::from_secs(30);

pub enum ReconnectTicketSource<
    T: CentralEndpointTarget = super::person_link_settings::PersonLinkUrl,
> {
    Central {
        client: Arc<CentralPersonLinkClient<T>>,
        scope: TicketScope,
    },
    ConfigFile(watch::Receiver<WorkspaceTicketBytes>),
}

impl<T: CentralEndpointTarget> ReconnectTicketSource<T> {
    async fn fresh_ticket_with_permit(
        &self,
        permit: BrokerDialPermit,
    ) -> Result<WorkspaceTicketBytes, PersonLinkError> {
        match self {
            Self::Central { client, scope } => client
                .issue_machine_capability_ticket_with_permit(
                    scope.machine_id.clone(),
                    scope.workspace_ids.clone(),
                    permit,
                )
                .await
                .map(|issued| issued.ticket),
            Self::ConfigFile(latest) => Ok(latest.borrow().clone()),
        }
    }

    fn is_central(&self) -> bool {
        matches!(self, Self::Central { .. })
    }
}

pub enum LinkLifecycleEvent {
    ConnectionLost(ConnectionNumber),
    TicketAccepted(ConnectionNumber),
    TicketRefused(ConnectionNumber),
}

// Backoff and the ticket answer are mutually exclusive. Keep the absolute deadline across
// irrelevant outputs, including old ticket answers that must not postpone a retry.
struct Deadline {
    at: LinkInstant,
    event: ReconnectEvent,
}

impl Deadline {
    fn ticket(clock: &dyn LinkClock, connection: ConnectionNumber) -> Self {
        Self {
            at: clock.now().after(TICKET_ANSWER_LIMIT),
            event: ReconnectEvent::TicketTimedOut(connection),
        }
    }
}

async fn deadline_event(clock: &dyn LinkClock, deadline: Option<&Deadline>) -> ReconnectEvent {
    match deadline {
        Some(deadline) => {
            clock.sleep_until(deadline.at).await;
            deadline.event
        }
        None => std::future::pending().await,
    }
}

async fn claim_reconnector_probe(
    login_pause: &Arc<LoginPauseCoordinator>,
    clock: &dyn LinkClock,
) -> Result<Option<PauseProbeGuard>, Duration> {
    loop {
        match login_pause.try_claim_paused_probe(clock.now()) {
            PauseProbeDecision::Proceed => return Ok(None),
            PauseProbeDecision::Claimed(guard) => return Ok(Some(guard)),
            PauseProbeDecision::DeferUntil(next_probe_at) => {
                let now = clock.now();
                return Err(Duration::from_millis(
                    next_probe_at.as_millis().saturating_sub(now.as_millis()),
                ));
            }
            PauseProbeDecision::AwaitInFlight(wait) => wait.await,
        }
    }
}

pub struct ReconnectPorts {
    pub gateway: Arc<dyn LinkDialer>,
    pub clock: Arc<dyn LinkClock>,
    pub diagnostics: Arc<dyn DiagnosticSink>,
    pub login_pause: Arc<LoginPauseCoordinator>,
}

pub async fn run_link_reconnector<T: CentralEndpointTarget>(
    ports: ReconnectPorts,
    machine_id: MachineId,
    tickets: ReconnectTicketSource<T>,
    initial_connection: ConnectionNumber,
    mut lifecycle: mpsc::UnboundedReceiver<LinkLifecycleEvent>,
) {
    let clock = ports.clock.as_ref();
    let gateway = ports.gateway;
    let diagnostics = ports.diagnostics;
    let login_pause = ports.login_pause;
    let mut wake = login_pause.subscribe_wake();
    let mut machine = ReconnectMachine::connected(initial_connection);
    let mut deadline = None;
    loop {
        let previous = machine.state();
        let mut action = tokio::select! {
            biased;
            output = lifecycle.recv() => {
                let Some(output) = output else { return };
                match output {
                    LinkLifecycleEvent::ConnectionLost(connection) => {
                        let action = loop {
                            match login_pause.apply_link_lost(&mut machine, connection, clock.now()) {
                                LinkLostStep::AwaitSettlement(wait) => wait.await,
                                LinkLostStep::Action(action) => break action,
                            }
                        };
                        if matches!(
                            action,
                            ReconnectAction::DialNow | ReconnectAction::PresentTicketNow
                        ) {
                            let _ = wake.borrow_and_update();
                        }
                        action
                    }
                    LinkLifecycleEvent::TicketAccepted(connection) => {
                        let action = machine.apply(ReconnectEvent::TicketAccepted(connection));
                        if matches!(previous, ReconnectState::AwaitingTicket { .. })
                            && matches!(machine.state(), ReconnectState::Connected { .. })
                        {
                            login_pause.clear_pause_for_connection();
                        }
                        action
                    }
                    LinkLifecycleEvent::TicketRefused(connection) => {
                        machine.apply(ReconnectEvent::TicketRefused(connection))
                    }
                }
            }
            changed = wake.changed() => {
                if changed.is_err() {
                    return;
                }
                let _ = wake.borrow_and_update();
                login_pause.apply_reconnector_wake(&mut machine)
            }
            event = deadline_event(clock, deadline.as_ref()) => machine.apply(event),
        };
        if matches!(previous, ReconnectState::AwaitingTicket { .. })
            && let ReconnectState::Connected { connection } = machine.state()
        {
            deadline = None;
            diagnostics.emit(GatewayDiagnostic::Reconnected(connection.0));
        }

        // Finish a dial before taking another wake. The transport reserves its connection
        // number before awaiting the handshake and releases it on failure.
        match action {
            ReconnectAction::DialNow => {
                let outcome = match if tickets.is_central() {
                    claim_reconnector_probe(&login_pause, clock).await
                } else {
                    Ok(None)
                } {
                    Err(delay) => ReconnectEvent::LoginPausedUntil(delay),
                    Ok(probe_guard) => {
                        let expected_gen = probe_guard.as_ref().map(PauseProbeGuard::generation);
                        let permit = expected_gen
                            .map_or(BrokerDialPermit::Ordinary, BrokerDialPermit::PausedProbe);
                        let _probe_guard = probe_guard;
                        match Box::pin(tickets.fresh_ticket_with_permit(permit)).await {
                            Ok(ticket) => {
                                if tickets.is_central() && login_pause.is_paused() {
                                    login_pause.clear_pause_for_connection();
                                }
                                match gateway.dial_introduced(machine_id, ticket).await {
                                    Ok(dial) => ReconnectEvent::DialSucceeded(dial),
                                    Err(error) => {
                                        diagnostics.emit(GatewayDiagnostic::DialRefused(
                                            error.to_string(),
                                        ));
                                        ReconnectEvent::DialFailed
                                    }
                                }
                            }
                            Err(error) if error.is_login_pause_superseded() => {
                                let delay = match login_pause.status() {
                                    LoginPauseStatus::Paused { next_probe_at, .. } => {
                                        Duration::from_millis(
                                            next_probe_at
                                                .as_millis()
                                                .saturating_sub(clock.now().as_millis()),
                                        )
                                    }
                                    LoginPauseStatus::Active => Duration::ZERO,
                                };
                                ReconnectEvent::LoginPausedUntil(delay)
                            }
                            Err(error) => {
                                if let Some(marker_at_attempt) = error.login_required_baseline() {
                                    let now = clock.now();
                                    let (_, due_at) = login_pause.enter_or_advance_pause_from(
                                        expected_gen,
                                        now,
                                        marker_at_attempt,
                                    );
                                    if login_pause.take_entered_diagnostic() {
                                        diagnostics.emit(GatewayDiagnostic::TicketRefused(
                                            error.to_string(),
                                        ));
                                    }
                                    let delay = Duration::from_millis(
                                        due_at.as_millis().saturating_sub(now.as_millis()),
                                    );
                                    ReconnectEvent::LoginPausedUntil(delay)
                                } else {
                                    diagnostics
                                        .emit(GatewayDiagnostic::TicketRefused(error.to_string()));
                                    ReconnectEvent::DialFailed
                                }
                            }
                        }
                    }
                };
                action = machine.apply(outcome);
                if let ReconnectState::AwaitingTicket { connection, .. } = machine.state() {
                    deadline = Some(Deadline::ticket(clock, connection));
                }
            }
            ReconnectAction::PresentTicketNow => {
                let ReconnectState::AwaitingTicket { connection, .. } = machine.state() else {
                    continue;
                };
                let probe_guard = if tickets.is_central() {
                    match claim_reconnector_probe(&login_pause, clock).await {
                        Ok(guard) => guard,
                        Err(delay) => {
                            action = machine.apply(ReconnectEvent::LoginPausedUntil(delay));
                            if let ReconnectAction::WaitBackoff(wait_delay) = action {
                                deadline = Some(Deadline {
                                    at: clock.now().after(wait_delay),
                                    event: ReconnectEvent::BackoffElapsed,
                                });
                            }
                            continue;
                        }
                    }
                } else {
                    None
                };
                let expected_gen = probe_guard.as_ref().map(PauseProbeGuard::generation);
                let permit =
                    expected_gen.map_or(BrokerDialPermit::Ordinary, BrokerDialPermit::PausedProbe);
                let _probe_guard = probe_guard;
                match Box::pin(tickets.fresh_ticket_with_permit(permit)).await {
                    Ok(ticket) => {
                        if tickets.is_central() && login_pause.is_paused() {
                            login_pause.clear_pause_for_connection();
                        }
                        gateway.send_command(GatewayCommand::RefreshWorkspaceTicket(ticket));
                        deadline = Some(Deadline::ticket(clock, connection));
                    }
                    Err(error) if error.is_login_pause_superseded() => {
                        let delay = match login_pause.status() {
                            LoginPauseStatus::Paused { next_probe_at, .. } => {
                                Duration::from_millis(
                                    next_probe_at
                                        .as_millis()
                                        .saturating_sub(clock.now().as_millis()),
                                )
                            }
                            LoginPauseStatus::Active => Duration::ZERO,
                        };
                        action = machine.apply(ReconnectEvent::LoginPausedUntil(delay));
                    }
                    Err(error) => {
                        if let Some(marker_at_attempt) = error.login_required_baseline() {
                            let now = clock.now();
                            let (_, due_at) = login_pause.enter_or_advance_pause_from(
                                expected_gen,
                                now,
                                marker_at_attempt,
                            );
                            if login_pause.take_entered_diagnostic() {
                                diagnostics
                                    .emit(GatewayDiagnostic::TicketRefused(error.to_string()));
                            }
                            let delay = Duration::from_millis(
                                due_at.as_millis().saturating_sub(now.as_millis()),
                            );
                            action = machine.apply(ReconnectEvent::LoginPausedUntil(delay));
                        } else {
                            diagnostics.emit(GatewayDiagnostic::TicketRefused(error.to_string()));
                            action = machine.apply(ReconnectEvent::TicketRefused(connection));
                        }
                    }
                }
            }
            ReconnectAction::WaitBackoff(_) | ReconnectAction::Idle => {}
        }
        if let ReconnectAction::WaitBackoff(delay) = action {
            deadline = Some(Deadline {
                at: clock.now().after(delay),
                event: ReconnectEvent::BackoffElapsed,
            });
        }
    }
}
