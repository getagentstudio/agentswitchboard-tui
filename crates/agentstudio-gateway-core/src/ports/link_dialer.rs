use agentstudio_link_core::GatewayCommand;
use agentstudio_link_wire::{ConnectionNumber, WorkspaceTicketBytes};
use futures_util::future::BoxFuture;
use workspace_capability_ticket::MachineId;
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct LinkDialError {
    pub reason: String,
}
pub trait LinkDialer: Send + Sync + 'static {
    fn dial_introduced(
        &self,
        machine_id: MachineId,
        ticket: WorkspaceTicketBytes,
    ) -> BoxFuture<'_, Result<ConnectionNumber, LinkDialError>>;
    fn send_command(&self, command: GatewayCommand);
}
/// How the source tells the link what to do (in production, `GatewayHandle::send`).
pub type LinkCommands = std::sync::Arc<dyn Fn(GatewayCommand) + Send + Sync>;
