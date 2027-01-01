use agentstudio_gateway_core::{
    ports::{
        diagnostic_sink::NoopDiagnosticSink,
        link_dialer::{LinkDialError, LinkDialer},
    },
    remote::{
        gateway_link_reconnector::{
            LinkLifecycleEvent, ReconnectPorts, ReconnectTicketSource, run_link_reconnector,
        },
        login_pause::LoginPauseCoordinator,
        person_link_settings::PersonLinkUrl,
    },
};
use agentstudio_link_core::GatewayCommand;
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use futures_util::future::BoxFuture;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use workspace_capability_ticket::MachineId;
struct Dialer(mpsc::UnboundedSender<WorkspaceTicketBytes>);
impl LinkDialer for Dialer {
    fn dial_introduced(
        &self,
        _: MachineId,
        ticket: WorkspaceTicketBytes,
    ) -> BoxFuture<'_, Result<ConnectionNumber, LinkDialError>> {
        let _ = self.0.send(ticket);
        Box::pin(async { Ok(ConnectionNumber(2)) })
    }
    fn send_command(&self, command: GatewayCommand) {
        if let GatewayCommand::RefreshWorkspaceTicket(ticket) = command {
            let _ = self.0.send(ticket);
        }
    }
}
#[tokio::test]
async fn stale_loss_is_ignored_and_ticket_timeout_retries_with_latest_ticket() {
    let (tx, mut calls) = mpsc::unbounded_channel();
    let clock = Arc::new(super::Clock::default());
    let ports = ReconnectPorts {
        gateway: Arc::new(Dialer(tx)),
        clock: clock.clone(),
        diagnostics: Arc::new(NoopDiagnosticSink),
        login_pause: Arc::new(LoginPauseCoordinator::new()),
    };
    let (latest, tickets) = watch::channel(WorkspaceTicketBytes::new(vec![1]).unwrap());
    let (events, rx) = mpsc::unbounded_channel();
    let machine = MachineId::from_bytes(
        *uuid::Uuid::parse_str("01938a3e-7c2d-7a11-8b22-334455667731")
            .unwrap()
            .as_bytes(),
    )
    .unwrap();
    let mut run = Box::pin(run_link_reconnector::<PersonLinkUrl>(
        ports,
        machine,
        ReconnectTicketSource::ConfigFile(tickets),
        ConnectionNumber(1),
        rx,
    ));
    events
        .send(LinkLifecycleEvent::ConnectionLost(ConnectionNumber(0)))
        .unwrap();
    assert!(futures_util::poll!(&mut run).is_pending());
    assert!(calls.try_recv().is_err());
    events
        .send(LinkLifecycleEvent::ConnectionLost(ConnectionNumber(1)))
        .unwrap();
    assert!(futures_util::poll!(&mut run).is_pending());
    assert_eq!(calls.try_recv().unwrap().as_bytes(), &[1]);
    latest.send_replace(WorkspaceTicketBytes::new(vec![2]).unwrap());
    clock.0.send_replace(30_000);
    assert!(futures_util::poll!(&mut run).is_pending());
    assert!(calls.try_recv().is_err());
    clock.0.send_replace(60_000);
    assert!(futures_util::poll!(&mut run).is_pending());
    assert_eq!(calls.try_recv().unwrap().as_bytes(), &[2]);
    events
        .send(LinkLifecycleEvent::TicketAccepted(ConnectionNumber(2)))
        .unwrap();
    assert!(futures_util::poll!(&mut run).is_pending());
    clock.0.send_replace(120_000);
    assert!(futures_util::poll!(&mut run).is_pending());
    assert!(calls.try_recv().is_err());
    drop(events);
    run.await;
}
