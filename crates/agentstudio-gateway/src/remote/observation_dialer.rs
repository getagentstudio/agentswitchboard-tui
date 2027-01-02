//! One extra admitted QUIC connection per concurrent observation. The
//! existing connection still carries commands, page reads and one observer.
use super::gateway_link_reconnector::ReconnectTicketSource;
use super::link_session_addresses::LinkSessionAddresses;
use super::link_session_source::ObservationLink;
use super::login_pause::{
    BrokerDialPermit, LoginPauseCoordinator, PauseProbeDecision, PauseProbeGuard,
};
use super::machine_link_tasks::{
    MachineLinkRefusal, OwnedTask, keep_link_ticket_fresh, link_session_source, open_machine_link,
};
use super::person_link_ticket_refresh::RenewalRole;
use crate::desktop_link_dialer::QuichePeerDirectoryAdapter;
use agentstudio_gateway_core::ports::{
    central_endpoint::CentralEndpointTarget,
    diagnostic_sink::{DiagnosticSink, GatewayDiagnostic},
};
use agentstudio_link_quiche::{GatewayCommand, LinkClock};
use std::sync::Arc;
use workspace_capability_ticket::MachineId;

pub(crate) struct ObservationDialer<T: CentralEndpointTarget> {
    pub machine: MachineId,
    pub tickets: ReconnectTicketSource<T>,
    pub directory: QuichePeerDirectoryAdapter,
    pub clock: Arc<dyn LinkClock>,
    pub addresses: Arc<dyn LinkSessionAddresses>,
    pub diagnostics: Arc<dyn DiagnosticSink>,
    pub login_pause: Arc<LoginPauseCoordinator>,
}

impl<T: CentralEndpointTarget> ObservationDialer<T> {
    pub fn install(
        self,
        source: super::link_session_source::LinkSessionSource,
    ) -> super::link_session_source::LinkSessionSource {
        let shared = Arc::new(self);
        source.with_observation_links(Arc::new(move || {
            let dialer = shared.clone();
            Box::pin(async move {
                dialer
                    .open()
                    .await
                    .map_err(|_| crate::session::session_source::SessionSourceError::Unavailable)
            })
        }))
    }
    async fn open(&self) -> Result<ObservationLink, MachineLinkRefusal> {
        let (ticket, expires) = match &self.tickets {
            ReconnectTicketSource::ConfigFile(current) => (current.borrow().clone(), None),
            ReconnectTicketSource::Central { client, scope } => {
                let probe_guard = loop {
                    match self.login_pause.try_claim_paused_probe(self.clock.now()) {
                        PauseProbeDecision::Proceed => break None,
                        PauseProbeDecision::Claimed(guard) => break Some(guard),
                        PauseProbeDecision::DeferUntil(_) => {
                            return Err(MachineLinkRefusal::TicketUnanswered);
                        }
                        PauseProbeDecision::AwaitInFlight(wait) => wait.await,
                    }
                };
                let expected_gen = probe_guard.as_ref().map(PauseProbeGuard::generation);
                let permit =
                    expected_gen.map_or(BrokerDialPermit::Ordinary, BrokerDialPermit::PausedProbe);
                let _probe_guard = probe_guard;
                let issued = match client
                    .issue_machine_capability_ticket_with_permit(
                        scope.machine_id.clone(),
                        scope.workspace_ids.clone(),
                        permit,
                    )
                    .await
                {
                    Ok(issued) => {
                        if self.login_pause.is_paused() {
                            self.login_pause.clear_pause_for_connection();
                        }
                        issued
                    }
                    Err(error) if error.is_login_pause_superseded() => {
                        return Err(MachineLinkRefusal::TicketUnanswered);
                    }
                    Err(error) => {
                        if let Some(marker_at_attempt) = error.login_required_baseline() {
                            let _ = self.login_pause.enter_or_advance_pause_from(
                                expected_gen,
                                self.clock.now(),
                                marker_at_attempt,
                            );
                            if self.login_pause.take_entered_diagnostic() {
                                self.diagnostics
                                    .emit(GatewayDiagnostic::TicketRefused(error.to_string()));
                            }
                        }
                        return Err(error.into());
                    }
                };
                (issued.ticket, Some(issued.expires_at_ms))
            }
        };
        let mut link = open_machine_link(
            self.machine,
            ticket,
            self.directory.clone(),
            self.clock.clone(),
        )
        .await?;
        let gateway = link.gateway;
        // A loss ends this stream. Its client owns the backoff and the next
        // dial, so an abandoned observation can never redial in the background.
        let refresh = match (&self.tickets, expires) {
            (ReconnectTicketSource::Central { client, scope }, Some(expires)) => {
                link.renewal.role = RenewalRole::Observation;
                keep_link_ticket_fresh(
                    link.renewal,
                    client.clone(),
                    self.diagnostics.clone(),
                    self.clock.clone(),
                    scope.clone(),
                    expires,
                    link.refresh_requests,
                    self.login_pause.clone(),
                )
            }
            (ReconnectTicketSource::ConfigFile(current), _) => {
                let mut updates = current.clone();
                let sender = gateway.clone();
                OwnedTask(tokio::spawn(async move {
                    while updates.changed().await.is_ok() {
                        let ticket = updates.borrow_and_update().clone();
                        sender.send(GatewayCommand::RefreshWorkspaceTicket(ticket));
                    }
                }))
            }
            _ => return Err(MachineLinkRefusal::TicketUnanswered),
        };
        let outputs = futures_util::stream::unfold(link.outputs, |mut outputs| async move {
            outputs.recv().await.map(|output| (output, outputs))
        });
        let source = link_session_source(
            gateway,
            link.connection,
            outputs,
            self.addresses.clone(),
            self.clock.clone(),
        );
        Ok(ObservationLink {
            source,
            lifetime: Box::new((
                refresh,
                link.refresh_now,
                link.handoff,
                link.open_connection,
            )),
        })
    }
}

#[cfg(test)]
#[path = "observation_dialer_test.rs"]
mod tests;

#[cfg(test)]
#[path = "observation_pause_coordination_test.rs"]
mod pause_coordination_tests;
