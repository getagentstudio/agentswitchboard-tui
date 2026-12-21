use agentstudio_gateway_core::ports::{
    link_dialer::{LinkDialError, LinkDialer},
    peer_directory::PeerDirectoryPort,
};
use agentstudio_link_core::{
    DirectoryFeedEvent, FeedApplyRefusal, GatewayCommand, PeerIdentity, PeerIdentityNotCurrent,
};
use agentstudio_link_quiche::{
    GatewayHandle, PeerDirectory, WindowProfile, connect_gateway_introduced,
};
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use futures_util::future::BoxFuture;
use workspace_capability_ticket::MachineId;
#[derive(Clone)]
pub(crate) struct QuichePeerDirectoryAdapter(pub PeerDirectory);
impl PeerDirectoryPort for QuichePeerDirectoryAdapter {
    fn apply(&self, event: DirectoryFeedEvent) -> Result<(), FeedApplyRefusal> {
        self.0.apply(event)
    }
    fn reset_subscription(&self) {
        self.0.reset_subscription()
    }
    fn notify(&self) {
        self.0.notify()
    }
    fn dial_target(
        &self,
        machine_id: MachineId,
        now: u64,
    ) -> Result<PeerIdentity, PeerIdentityNotCurrent> {
        self.0.dial_target(machine_id, now)
    }
    fn check_current(&self, pin: &PeerIdentity, now: u64) -> Result<(), PeerIdentityNotCurrent> {
        self.0.check_current(pin, now)
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.0.subscribe()
    }
}
pub(crate) struct QuicheLinkDialer {
    pub gateway: GatewayHandle,
    pub directory: QuichePeerDirectoryAdapter,
}
impl LinkDialer for QuicheLinkDialer {
    fn dial_introduced(
        &self,
        machine_id: MachineId,
        ticket: WorkspaceTicketBytes,
    ) -> BoxFuture<'_, Result<ConnectionNumber, LinkDialError>> {
        Box::pin(async move {
            connect_gateway_introduced(
                &self.gateway,
                &self.directory.0,
                machine_id,
                ticket,
                WindowProfile::Narrow,
            )
            .await
            .map(|dial| dial.connection)
            .map_err(|error| LinkDialError {
                reason: error.to_string(),
            })
        })
    }
    fn send_command(&self, command: GatewayCommand) {
        self.gateway.send(command)
    }
}

#[cfg(test)]
#[path = "desktop_link_dialer_test.rs"]
mod tests;
