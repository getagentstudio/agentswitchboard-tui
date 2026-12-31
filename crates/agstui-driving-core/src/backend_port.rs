use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments, SessionApprovalsReply,
};
use agentstudio_gateway_contract::observation_records::SessionObservation;
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandArguments, SessionCommandResult,
    SessionCommandStatusArguments,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_gateway_contract::session_focus_wire::{SessionFocusArguments, SessionFocusResult};
use agentstudio_gateway_contract::session_list_wire::{SessionListArguments, SessionListReply};
use agentstudio_gateway_contract::session_read_wire::{
    ReadPageArguments, ReadPageReply, SearchArguments, SearchReply,
};
use agentstudio_link_core::LinkClock;
use futures_util::future::BoxFuture;
use futures_util::future::{Either, select};
use futures_util::stream::BoxStream;
use std::{future::Future, pin::pin, time::Duration};

/// Client-side session-list budget strictly > gateway's 20s SESSION_LIST_REFRESH_BUDGET.
pub const SESSION_LIST_CALL_BUDGET: Duration = Duration::from_secs(25);
/// Link driving command call bound (gateway A17 10s + 5s transport slack).
pub const COMMAND_CALL_BUDGET: Duration = Duration::from_secs(15);
/// The provider gets 60 s, the link 65 s, and the screen five more seconds.
pub const LONG_COMMAND_CLIENT_BUDGET: Duration = Duration::from_secs(70);
/// Allows a queued 20s refresh plus 10s connect, 30s call and 5s transport slack.
/// Longer queues require retrying with the original operation ID.
pub const APPROVAL_CALL_BUDGET: Duration = Duration::from_secs(65);
/// Focus / capabilities / create call bound (Person-Link / local gateway metadata).
pub const METADATA_CALL_BUDGET: Duration = Duration::from_secs(65);

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BackendError {
    #[error("backend call timed out after {budget:?}")]
    TimedOut { budget: Duration },
    #[error("backend transport error: {message}")]
    Transport { message: String },
}

/// An answered capabilities read may carry a refusal. Transport failures
/// remain separate in the backend call's outer result.
pub type CapabilitiesResult = Result<
    Box<agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities>,
    String,
>;

pub type ObservationStream = BoxStream<'static, Result<SessionObservation, BackendError>>;

/// Shape-independent async backend port shared by desktop `DEL-4b` (FD 3 relay / gateway)
/// and future M7 iOS (`InProcessGateway` / `GatewayService`).
pub trait GatewayBackendPort: Send + Sync {
    fn list_sessions(
        &self,
        args: SessionListArguments,
    ) -> BoxFuture<'_, Result<SessionListReply, BackendError>>;
    fn read_page(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<ReadPageReply, BackendError>>;
    fn search(&self, args: SearchArguments) -> BoxFuture<'_, Result<SearchReply, BackendError>>;
    fn observe(&self, target: SessionRef)
    -> BoxFuture<'_, Result<ObservationStream, BackendError>>;
    /// Reopen a follow and transfer its exact page cut when the backend reads
    /// one. A stream-only source still needs the ordinary page operation.
    fn observe_return(
        &self,
        args: ReadPageArguments,
    ) -> BoxFuture<'_, Result<(ObservationStream, Option<ReadPageReply>), BackendError>> {
        Box::pin(async move { self.observe(args.target).await.map(|stream| (stream, None)) })
    }
    fn focus_session(
        &self,
        args: SessionFocusArguments,
    ) -> BoxFuture<'_, Result<SessionFocusResult, BackendError>>;
    fn submit_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>>;
    fn interrupt_command(
        &self,
        args: SessionCommandArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>>;
    fn command_status(
        &self,
        args: SessionCommandStatusArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>>;
    fn read_body_range(
        &self,
        args: SessionBodyRangeArguments,
    ) -> BoxFuture<'_, Result<SessionCommandResult, BackendError>>;
    /// None means this gateway does not implement local tab sampling.
    fn session_activity(
        &self,
        _query: agentstudio_gateway_contract::session_activity::ActivityQuery,
    ) -> BoxFuture<
        '_,
        Result<Option<agentstudio_gateway_contract::session_activity::ActivityReply>, BackendError>,
    > {
        Box::pin(async { Ok(None) })
    }
    fn list_approvals(
        &self,
        args: SessionApprovalsArguments,
    ) -> BoxFuture<'_, Result<SessionApprovalsReply, BackendError>>;
    fn decide_approval(
        &self,
        args: ApprovalDecideArguments,
    ) -> BoxFuture<'_, Result<ApprovalDecideReply, BackendError>>;
    fn create_session(
        &self,
        args: SessionCreateArguments,
    ) -> BoxFuture<'_, Result<SessionCreateReply, BackendError>>;
    fn client_tool(
        &self,
        _tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
    ) -> BoxFuture<'_, Result<serde_json::Value, BackendError>> {
        Box::pin(async {
            Err(BackendError::Transport {
                message: "client tools unavailable".into(),
            })
        })
    }
    fn session_capabilities(
        &self,
        args: SessionCapabilitiesArguments,
    ) -> BoxFuture<'_, Result<crate::CapabilitiesResult, BackendError>>;
}

/// Drop the losing future. A timeout cannot establish whether the backend acted.
pub async fn run_with_budget<T, F>(
    clock: &dyn LinkClock,
    budget: Duration,
    fut: F,
) -> Result<T, BackendError>
where
    F: Future<Output = Result<T, BackendError>>,
{
    let deadline = clock.sleep_until(clock.now().after(budget));
    match select(pin!(fut), deadline).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(BackendError::TimedOut { budget }),
    }
}
