//! One retry loop per running gateway. The link owns connection numbers and checks each
//! introduction. Only an accepted ticket ends recovery.

use std::sync::Arc;
use std::time::Duration;

use agentstudio_link_core::LinkInstant;
use agentstudio_link_quiche::{
    GatewayCommand, GatewayHandle, LinkClock, PeerDirectory, WindowProfile,
    connect_gateway_introduced,
};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use tokio::sync::{mpsc, watch};
use workspace_capability_ticket::MachineId;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};
use super::gateway_reconnect_plan::{
    ReconnectAction, ReconnectEvent, ReconnectMachine, ReconnectState,
};
use super::person_link_ticket_refresh::TicketScope;

pub(crate) const TICKET_ANSWER_LIMIT: Duration = Duration::from_secs(30);

pub(crate) enum ReconnectTicketSource {
    Central {
        client: Arc<CentralPersonLinkClient>,
        scope: TicketScope,
    },
    ConfigFile(watch::Receiver<WorkspaceTicketBytes>),
}

impl ReconnectTicketSource {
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

pub(crate) enum LinkLifecycleEvent {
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

pub(crate) async fn run_link_reconnector(
    gateway: GatewayHandle,
    directory: PeerDirectory,
    machine_id: MachineId,
    tickets: ReconnectTicketSource,
    initial_connection: ConnectionNumber,
    mut lifecycle: mpsc::UnboundedReceiver<LinkLifecycleEvent>,
    mut wake: watch::Receiver<u64>,
) {
    let clock = gateway.clock().as_ref();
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
            eprintln!("gateway-link reconnected connection={}", connection.0);
        }

        // Finish a dial before taking another wake. The transport reserves its connection
        // number before awaiting the handshake and releases it on failure.
        match action {
            ReconnectAction::DialNow => {
                let outcome = match tickets.fresh_ticket().await {
                    Ok(ticket) => match connect_gateway_introduced(
                        &gateway,
                        &directory,
                        machine_id,
                        ticket,
                        WindowProfile::Narrow,
                    )
                    .await
                    {
                        Ok(dial) => ReconnectEvent::DialSucceeded(dial.connection),
                        Err(error) => {
                            eprintln!("gateway-link reconnect-dial-refused reason={error}");
                            ReconnectEvent::DialFailed
                        }
                    },
                    Err(error) => {
                        eprintln!("gateway-link reconnect-ticket-refused reason={error}");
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
                        gateway.send(GatewayCommand::RefreshWorkspaceTicket(ticket));
                        deadline = Some(Deadline::ticket(clock, connection));
                    }
                    Err(error) => {
                        eprintln!("gateway-link reconnect-ticket-refused reason={error}");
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
