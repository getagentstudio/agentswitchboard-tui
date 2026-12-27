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

use agentstudio_link_core::request_ids::uuid_v7;
pub use central_link_protocol::session_create_rpc::is_forbidden_remote_mode;

pub(crate) fn setting(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.contains('\0')
}

fn absolute_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && !path.contains('\0')
        && !path.split('/').any(|segment| segment == "..")
}

pub(crate) fn valid_create(args: &SessionCreateArguments) -> bool {
    !args.delegate
        && uuid_v7(&args.operation_id)
        && uuid_v7(&args.target_machine_id)
        && args.workspace_id.as_deref().is_none_or(uuid_v7)
        && absolute_path(&args.working_directory)
        && setting(&args.mode)
        && !is_forbidden_remote_mode(&args.mode)
        && [&args.model, &args.effort, &args.fast]
            .into_iter()
            .all(|s| s.as_deref().is_none_or(setting))
        && args.work_roots.len() <= 64
        && args.work_roots.iter().all(|root| absolute_path(root))
}
