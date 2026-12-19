//! Optional workspace operations for an attached session. GatewayService owns scope checks.
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionCapabilitiesArguments, SessionCapabilitiesReply, SessionCreateArguments,
    SessionCreateReply, SessionFsFindArguments, SessionFsFindReply,
};
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

pub trait SessionWorkspaceExtSource: Send + Sync {
    fn create_session(
        &self,
        args: SessionCreateArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionCreateReply>;
    fn capabilities(
        &self,
        args: SessionCapabilitiesArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionCapabilitiesReply>;
    fn fs_find(
        &self,
        args: SessionFsFindArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, SessionFsFindReply>;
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
