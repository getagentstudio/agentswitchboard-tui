use super::GatewayResponse;
use agentstudio_gateway_contract::local_gateway_wire::{
    EnvelopeCode, EnvelopeError, EnvelopeRefusal, WIRE_VERSION,
};
use agentstudio_gateway_core::service::GatewayCallOutcome;
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::{Response, StatusCode, body::Frame};
pub(super) fn into_http(outcome: GatewayCallOutcome) -> GatewayResponse {
    match outcome {
        GatewayCallOutcome::UnaryJson { body } => json_body(StatusCode::OK, body),
        GatewayCallOutcome::Refusal(code) => refusal(code),
        GatewayCallOutcome::Observation(stream) => {
            let body = stream.map(|frame| {
                Ok::<_, std::convert::Infallible>(Frame::data(frame.encoded_sse_bytes))
            });
            let mut response = Response::new(StreamBody::new(body).boxed_unsync());
            response.headers_mut().insert(
                hyper::header::CONTENT_TYPE,
                hyper::header::HeaderValue::from_static("text/event-stream; charset=utf-8"),
            );
            response.headers_mut().insert(
                hyper::header::CACHE_CONTROL,
                hyper::header::HeaderValue::from_static("no-store"),
            );
            response
        }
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
