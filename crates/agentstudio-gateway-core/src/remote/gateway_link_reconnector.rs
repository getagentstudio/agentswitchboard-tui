//! One retry loop per running gateway. The link owns connection numbers and checks each
//! introduction. Only an accepted ticket ends recovery.

use std::sync::Arc;
use std::time::Duration;

use crate::ports::{
    central_endpoint::CentralEndpointTarget,
    diagnostic_sink::{DiagnosticSink, GatewayDiagnostic},
    link_dialer::LinkDialer,
};
use agentstudio_link_core::LinkInstant;
use agentstudio_link_core::{GatewayCommand, LinkClock};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use tokio::sync::{mpsc, watch};
use workspace_capability_ticket::MachineId;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};
use super::gateway_reconnect_plan::{
    ReconnectAction, ReconnectEvent, ReconnectMachine, ReconnectState,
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
    async fn fresh_ticket(&self) -> Result<WorkspaceTicketBytes, PersonLinkError> {
        match self {
            Self::Central { client, scope } => client
                .issue_machine_capability_ticket(
                    scope.machine_id.clone(),
                    scope.workspace_ids.clone(),
                )
                .await
                .map(|issued| issued.ticket),
            Self::ConfigFile(latest) => Ok(latest.borrow().clone()),
        }
    }
}

pub enum LinkLifecycleEvent {
    ConnectionLost(ConnectionNumber),
    TicketAccepted(ConnectionNumber),
    TicketRefused(ConnectionNumber),
}

impl From<LinkLifecycleEvent> for ReconnectEvent {
    fn from(event: LinkLifecycleEvent) -> Self {
        match event {
            LinkLifecycleEvent::ConnectionLost(number) => Self::LinkLost(number),
            LinkLifecycleEvent::TicketAccepted(number) => Self::TicketAccepted(number),
            LinkLifecycleEvent::TicketRefused(number) => Self::TicketRefused(number),
        }
    }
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

pub struct ReconnectPorts {
    pub gateway: Arc<dyn LinkDialer>,
    pub clock: Arc<dyn LinkClock>,
    pub diagnostics: Arc<dyn DiagnosticSink>,
}
pub async fn run_link_reconnector<T: CentralEndpointTarget>(
    ports: ReconnectPorts,
    machine_id: MachineId,
    tickets: ReconnectTicketSource<T>,
    initial_connection: ConnectionNumber,
    mut lifecycle: mpsc::UnboundedReceiver<LinkLifecycleEvent>,
    mut wake: watch::Receiver<u64>,
) {
    let clock = ports.clock.as_ref();
    let gateway = ports.gateway;
    let diagnostics = ports.diagnostics;
    let mut machine = ReconnectMachine::connected(initial_connection);
    let mut deadline = None;
    loop {
        let event = tokio::select! {
            biased;
            output = lifecycle.recv() => match output {
                Some(output) => output.into(),
                None => return,
            },
            changed = wake.changed() => {
                if changed.is_err() {
                    return;
                }
                ReconnectEvent::WakeImmediate
            }
            event = deadline_event(clock, deadline.as_ref()) => event,
        };
        let previous = machine.state();
        let mut action = machine.apply(event);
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
                let outcome = match tickets.fresh_ticket().await {
                    Ok(ticket) => match gateway.dial_introduced(machine_id, ticket).await {
                        Ok(dial) => ReconnectEvent::DialSucceeded(dial),
                        Err(error) => {
                            diagnostics.emit(GatewayDiagnostic::DialRefused(error.to_string()));
                            ReconnectEvent::DialFailed
                        }
                    },
                    Err(error) => {
                        diagnostics.emit(GatewayDiagnostic::TicketRefused(error.to_string()));
                        ReconnectEvent::DialFailed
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
                match tickets.fresh_ticket().await {
                    Ok(ticket) => {
                        gateway.send_command(GatewayCommand::RefreshWorkspaceTicket(ticket));
                        deadline = Some(Deadline::ticket(clock, connection));
                    }
                    Err(error) => {
                        diagnostics.emit(GatewayDiagnostic::TicketRefused(error.to_string()));
                        action = machine.apply(ReconnectEvent::TicketRefused(connection));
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
