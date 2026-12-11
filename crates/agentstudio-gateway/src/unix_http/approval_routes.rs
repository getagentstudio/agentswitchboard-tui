//! The screen's approval tools on the gateway's Unix socket (`R51`, `M16`):
//! `session_approvals_list` and `approval_decide`, answered through the gateway's approval
//! source and never over the link. Each call is recorded on stderr by tool and request id, with
//! no answer value, for checks.

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, SessionApprovalsArguments, SessionApprovalsReply,
};
use agentstudio_gateway_contract::local_gateway_wire::{EnvelopeCode, RequestId};
use tokio_util::sync::CancellationToken;

use super::GatewayResponse;
use super::tool_response_encoding::{encode_tool_response, refusal};
use crate::approvals::session_approval_source::{
    ApprovalDecision, ApprovalSourceError, SessionApprovalSource,
};
use crate::session::gateway_scope::GatewayScope;

/// Why a gateway with no approval source answers no approvals.
const NO_SOURCE: &str = "this gateway reads no approvals";
const CANCELLED: &str = "the request was cancelled";

pub(super) async fn answer_approval_tool(
    tool: &str,
    arguments: &str,
    scope: &GatewayScope,
    approvals: Option<&dyn SessionApprovalSource>,
    id: RequestId,
    cancellation: CancellationToken,
) -> GatewayResponse {
    if tool == "session_approvals_list" {
        let Ok(arguments) = serde_json::from_str::<SessionApprovalsArguments>(arguments) else {
            return refusal(EnvelopeCode::InvalidFrame);
        };
        if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
            return refusal(EnvelopeCode::ScopeDenied);
        }
        eprintln!("gateway-dispatch tool=session_approvals_list request={id:?}");
        let reply = match approvals {
            None => SessionApprovalsReply::Unavailable {
                reason: NO_SOURCE.to_owned(),
            },
            Some(source) => tokio::select! {
                () = cancellation.cancelled() => SessionApprovalsReply::Unavailable { reason: CANCELLED.to_owned() },
                listed = source.list_waiting_approvals(&arguments.target) => match listed {
                    Ok(items) => SessionApprovalsReply::Ready { items },
                    Err(ApprovalSourceError::Unavailable { reason }) => {
                        SessionApprovalsReply::Unavailable { reason }
                    }
                },
            },
        };
        return encode_tool_response(id, reply, false);
    }
    let Ok(arguments) = serde_json::from_str::<ApprovalDecideArguments>(arguments) else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    if !arguments.target.is_valid() || !scope.allows(&arguments.target) {
        return refusal(EnvelopeCode::ScopeDenied);
    }
    eprintln!(
        "gateway-dispatch tool=approval_decide request={id:?} approval={} operation={}",
        arguments.request_id, arguments.operation_id
    );
    let ApprovalDecideArguments {
        target,
        request_id,
        operation_id,
        answer,
    } = arguments;
    let decision = ApprovalDecision {
        request_id,
        operation_id,
        answer,
    };
    let reply = match approvals {
        None => ApprovalDecideReply::Unavailable {
            reason: NO_SOURCE.to_owned(),
        },
        Some(source) => tokio::select! {
            () = cancellation.cancelled() => ApprovalDecideReply::Unavailable { reason: CANCELLED.to_owned() },
            decided = source.decide_approval(&target, decision) => match decided {
                Ok(reply) => reply,
                Err(ApprovalSourceError::Unavailable { reason }) => {
                    ApprovalDecideReply::Unavailable { reason }
                }
            },
        },
    };
    eprintln!(
        "gateway-approval-decided request={id:?} outcome={}",
        decide_outcome(&reply)
    );
    encode_tool_response(id, reply, false)
}

#[cfg(test)]
#[path = "approval_routes_test.rs"]
mod tests;

const fn decide_outcome(reply: &ApprovalDecideReply) -> &'static str {
    match reply {
        ApprovalDecideReply::SavedDecision {} => "savedDecision",
        ApprovalDecideReply::AlreadyDecided { .. } => "alreadyDecided",
        ApprovalDecideReply::TooLate { .. } => "tooLate",
        ApprovalDecideReply::Invalid { .. } => "invalid",
        ApprovalDecideReply::NotVisible { .. } => "notVisible",
        ApprovalDecideReply::OperationConflict { .. } => "operationConflict",
        ApprovalDecideReply::Unavailable { .. } => "unavailable",
    }
}
