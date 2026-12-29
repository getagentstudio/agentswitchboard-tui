//! Typed calls use the same closed argument shapes, refusal order and response bounds.
use super::{GatewayCallOutcome, GatewayService, GatewayToolCall};
use crate::session::session_source::{DrivingCall, SessionSource};
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideArguments, SessionApprovalsArguments},
    local_gateway_wire::{EnvelopeCode, RequestId},
    session_command_wire::{
        SessionBodyRangeArguments, SessionCommandArguments, SessionCommandStatusArguments,
    },
    session_commands_ext_wire::{ClientTool, SessionCapabilitiesArguments, SessionCreateArguments},
    session_contract::{InspectArguments, ObserveArguments},
    session_focus_wire::SessionFocusArguments,
    session_list_wire::SessionListArguments,
    session_read_wire::{GatewayStatsArguments, ReadPageArguments, SearchArguments},
};
use tokio_util::sync::CancellationToken;
macro_rules! typed_call {
    ($method:ident,$tool:literal,$args:ty) => {
        pub async fn $method(
            &self,
            id: RequestId,
            args: $args,
            cancel: CancellationToken,
        ) -> GatewayCallOutcome {
            self.typed(id, $tool, args, cancel).await
        }
    };
}
impl<S: SessionSource + 'static> GatewayService<S> {
    async fn typed(
        &self,
        id: RequestId,
        tool: &str,
        args: impl serde::Serialize,
        cancel: CancellationToken,
    ) -> GatewayCallOutcome {
        let guard = cancel.clone().drop_guard();
        let Ok(raw_arguments) = serde_json::value::to_raw_value(&args) else {
            return GatewayCallOutcome::Refusal(EnvelopeCode::InvalidFrame);
        };
        // Account for the canonical envelope without constructing a second copy of a large prompt.
        let envelope = serde_json::json!({
            "id": id, "jsonrpc":"2.0", "method":"tools/call",
            "params":{"name":tool, "arguments":null}
        });
        let raw_request_bytes =
            envelope.to_string().len() - "null".len() + raw_arguments.get().len();
        let outcome = self
            .dispatch_tool_call(
                GatewayToolCall {
                    id,
                    tool_name: tool.into(),
                    raw_arguments,
                    accepts_event_stream: true,
                    raw_request_bytes,
                },
                cancel,
            )
            .await;
        if matches!(outcome, GatewayCallOutcome::Observation(_)) {
            guard.disarm();
        }
        outcome
    }
    typed_call!(inspect, "provider_session_inspect", InspectArguments);
    typed_call!(observe, "events_observe", ObserveArguments);
    typed_call!(read_page, "session_read_page", ReadPageArguments);
    typed_call!(search, "session_search", SearchArguments);
    typed_call!(switch_focus, "session_focus", SessionFocusArguments);
    typed_call!(list_sessions, "session_list", SessionListArguments);
    typed_call!(
        list_waiting_approvals,
        "session_approvals_list",
        SessionApprovalsArguments
    );
    typed_call!(decide_approval, "approval_decide", ApprovalDecideArguments);
    typed_call!(create_session, "session_create", SessionCreateArguments);
    typed_call!(
        capabilities,
        "session_capabilities",
        SessionCapabilitiesArguments
    );
    pub async fn client_tool(
        &self,
        id: RequestId,
        tool: ClientTool,
        cancel: CancellationToken,
    ) -> GatewayCallOutcome {
        let Ok(value) = serde_json::to_value(tool) else {
            return super::tool_json_encoding::refusal(EnvelopeCode::InvalidFrame);
        };
        let Some((name, args)) = value
            .get("tool")
            .and_then(serde_json::Value::as_str)
            .zip(value.get("arguments"))
        else {
            return super::tool_json_encoding::refusal(EnvelopeCode::InvalidFrame);
        };
        self.typed(id, name, args, cancel).await
    }
    typed_call!(stats, "gateway_stats", GatewayStatsArguments);
    pub async fn drive(
        &self,
        id: RequestId,
        call: DrivingCall,
        cancel: CancellationToken,
    ) -> GatewayCallOutcome {
        match call {
            DrivingCall::Submit { target, request } => {
                self.typed(
                    id,
                    "session_command_submit",
                    SessionCommandArguments { target, request },
                    cancel,
                )
                .await
            }
            DrivingCall::Interrupt { target, request } => {
                self.typed(
                    id,
                    "session_command_interrupt",
                    SessionCommandArguments { target, request },
                    cancel,
                )
                .await
            }
            DrivingCall::Status { target, command_id } => {
                self.typed(
                    id,
                    "session_command_status",
                    SessionCommandStatusArguments { target, command_id },
                    cancel,
                )
                .await
            }
            DrivingCall::BodyRange {
                target,
                command_id,
                request,
            } => {
                self.typed(
                    id,
                    "session_command_body_range",
                    SessionBodyRangeArguments {
                        target,
                        command_id,
                        request,
                    },
                    cancel,
                )
                .await
            }
        }
    }
}
