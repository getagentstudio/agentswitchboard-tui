//! Optional workspace operations for an attached session. GatewayService owns scope checks.
use agentstudio_gateway_contract::session_commands_ext_wire::{
    ClientTool, SessionCreateArguments, SessionCreateReply,
};
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

pub trait SessionWorkspaceExtSource: Send + Sync {
    fn start_machine(&self) -> Option<workspace_ids::MachineId>;
    fn admits_workspace(&self, machine: &workspace_ids::MachineId, workspace: &str) -> bool;
    fn create_session(
        &self,
        args: SessionCreateArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionCreateReply>;
    fn client_tool(
        &self,
        _tool: ClientTool,
        _cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<serde_json::Value, super::session_source::SessionSourceError>> {
        Box::pin(async { Err(super::session_source::SessionSourceError::Unavailable) })
    }
}

/// Mirrors the remote-create guard in central-link-protocol v0.1.233.
pub fn is_forbidden_remote_mode(mode: &str) -> bool {
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "" | "bypasspermissions"
            | "bypass-permissions"
            | "bypass_permissions"
            | "danger-full-access"
            | "danger_full_access"
            | "dangerfullaccess"
            | "full-access"
            | "full_access"
            | "fullaccess"
            | "yolo"
    )
}
