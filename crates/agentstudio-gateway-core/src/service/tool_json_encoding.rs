//! Bounded JSON-RPC responses shared by every transport.
use super::GatewayCallOutcome;
use crate::session::session_source::{SessionSourceError, SourceReadError};
use agentstudio_gateway_contract::local_gateway_wire::{
    EnvelopeCode, RESPONSE_BYTES, RequestId, TextContent, ToolResponse, ToolResult,
};
use serde::Serialize;

pub(super) fn encode_source_error(
    id: RequestId,
    error: impl Into<SourceReadError>,
) -> GatewayCallOutcome {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct ToolFailure<'message> {
        mcp_result: &'static str,
        kind: &'static str,
        message: &'message str,
    }
    let error = error.into();
    let kind = match error {
        SourceReadError::Source(SessionSourceError::Denied) => "notFound",
        SourceReadError::Source(
            SessionSourceError::Unavailable | SessionSourceError::RouterUnreachable,
        ) => "unavailable",
        SourceReadError::Cancelled => "cancelled",
    };
    encode_tool_response(
        id,
        ToolFailure {
            mcp_result: "error",
            kind,
            message: &error.to_string(),
        },
        true,
    )
}

/// A read tool's answer, refused as too large past `RESPONSE_BYTES`.
pub(super) fn encode_tool_response<T: Serialize>(
    id: RequestId,
    value: T,
    is_error: bool,
) -> GatewayCallOutcome {
    encode_within(id, value, is_error, RESPONSE_BYTES)
}

/// A tool answer refused as too large past `bound`: `RESPONSE_BYTES` for reads, the larger
/// `COMMAND_RESPONSE_BYTES` for a driving answer that may give a prompt back.
pub(super) fn encode_within<T: Serialize>(
    id: RequestId,
    value: T,
    is_error: bool,
    bound: usize,
) -> GatewayCallOutcome {
    let Ok(text) = serde_json::to_string(&value) else {
        return refusal(EnvelopeCode::Unavailable);
    };
    let response = ToolResponse {
        jsonrpc: "2.0",
        id,
        result: ToolResult {
            content: [TextContent { kind: "text", text }],
            structured_content: value,
            is_error,
        },
    };
    match serde_json::to_vec(&response) {
        Ok(body) if body.len() <= bound => GatewayCallOutcome::UnaryJson { body },
        Ok(_) => refusal(EnvelopeCode::FrameTooLarge),
        Err(_) => refusal(EnvelopeCode::Unavailable),
    }
}

pub(super) fn refusal(code: EnvelopeCode) -> GatewayCallOutcome {
    GatewayCallOutcome::Refusal(code)
}
