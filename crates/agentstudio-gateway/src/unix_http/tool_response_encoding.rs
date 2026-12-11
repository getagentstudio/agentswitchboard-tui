//! How the Unix gateway writes its answers: a tool result as MCP text plus structured content
//! within a byte bound, a source failure as an error result, and an envelope refusal with its
//! HTTP status.

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Response, StatusCode};
use serde::Serialize;

use agentstudio_gateway_contract::local_gateway_wire::{
    EnvelopeCode, EnvelopeError, EnvelopeRefusal, RESPONSE_BYTES, RequestId, TextContent,
    ToolResponse, ToolResult, WIRE_VERSION,
};

use super::GatewayResponse;
use crate::session::session_source::{SessionSourceError, SourceReadError};

pub(super) fn encode_source_error(
    id: RequestId,
    error: impl Into<SourceReadError>,
) -> GatewayResponse {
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
        SourceReadError::Source(SessionSourceError::Unavailable) => "unavailable",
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
) -> GatewayResponse {
    encode_within(id, value, is_error, RESPONSE_BYTES)
}

/// A tool answer refused as too large past `bound`: `RESPONSE_BYTES` for reads, the larger
/// `COMMAND_RESPONSE_BYTES` for a driving answer that may give a prompt back.
pub(super) fn encode_within<T: Serialize>(
    id: RequestId,
    value: T,
    is_error: bool,
    bound: usize,
) -> GatewayResponse {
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
        Ok(body) if body.len() <= bound => json_body(StatusCode::OK, body),
        Ok(_) => refusal(EnvelopeCode::FrameTooLarge),
        Err(_) => refusal(EnvelopeCode::Unavailable),
    }
}

pub(super) fn refusal(code: EnvelopeCode) -> GatewayResponse {
    let (status, message) = match code {
        EnvelopeCode::IncompatibleVersion => (
            StatusCode::UPGRADE_REQUIRED,
            "Unsupported AgentStudio-Wire-Version",
        ),
        EnvelopeCode::InvalidFrame => (StatusCode::BAD_REQUEST, "Invalid Gateway request frame"),
        EnvelopeCode::ScopeDenied => (
            StatusCode::FORBIDDEN,
            "Gateway request is outside attachment scope",
        ),
        EnvelopeCode::FrameTooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Gateway frame exceeds its byte limit",
        ),
        EnvelopeCode::ProtocolError => (
            StatusCode::BAD_GATEWAY,
            "Gateway source violated the 512 KiB item frame protocol limit",
        ),
        EnvelopeCode::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "Gateway is unavailable"),
    };
    let supported_versions =
        matches!(code, EnvelopeCode::IncompatibleVersion).then_some([WIRE_VERSION]);
    let content = EnvelopeRefusal {
        envelope_error: EnvelopeError {
            code,
            message,
            supported_versions,
        },
    };
    json_body(status, serde_json::to_vec(&content).unwrap_or_default())
}

pub(super) fn json_body(status: StatusCode, body: Vec<u8>) -> GatewayResponse {
    let mut response = Response::new(Full::new(Bytes::from(body)).boxed_unsync());
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}
