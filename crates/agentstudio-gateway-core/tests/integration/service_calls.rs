use super::Clock;
use agentstudio_gateway_contract::{
    local_gateway_wire::{COMMAND_REQUEST_BYTES, EnvelopeCode, REQUEST_BYTES, RequestId},
    session_contract::{
        EndpointRef, HistoryAvailability, InspectArguments, InspectResult, ObserveArguments,
        SessionReadiness, SessionRef,
    },
    session_read_wire::DecimalPosition,
};
use agentstudio_gateway_core::{
    service::{GatewayCallOutcome as Outcome, GatewayService, GatewayToolCall},
    session::{
        gateway_scope::GatewayScope,
        page_service::ReadLimits,
        session_source::{ObservationStream, SessionSource, SessionSourceError},
    },
};
use futures_util::{StreamExt, poll, stream};
use serde_json::{json, value::RawValue};
use std::{sync::Arc, task::Poll};
use tokio_util::sync::CancellationToken;
struct Source;
impl SessionSource for Source {
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        if request.target.session_id == "pending" {
            return std::future::pending().await;
        }
        Ok(InspectResult {
            target: request.target,
            readiness: SessionReadiness::SavedNotLoaded {
                history_id: "one".into(),
                saved_head: DecimalPosition(9),
            },
            history: HistoryAvailability::Available,
        })
    }
    async fn observe(
        &self,
        _: ObserveArguments,
        _: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        Ok(Box::pin(stream::pending()))
    }
}
pub(super) fn target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "01900000-0000-7000-8000-000000000060".into(),
            endpoint_id: "mac-one".into(),
        },
        session_id: "s-a".into(),
    }
}
fn service(clock: Arc<Clock>) -> GatewayService<Source> {
    GatewayService::new(
        Source,
        GatewayScope::Endpoint(target().endpoint),
        ReadLimits::CANDIDATE,
        clock,
    )
}
fn observation() -> ObserveArguments {
    ObserveArguments {
        target: target(),
        timeout_seconds: 100,
        max_events: 1,
        max_bytes: 512,
        after_sequence: None,
        epoch: None,
    }
}
fn call(name: &str, args: Box<RawValue>) -> GatewayToolCall {
    GatewayToolCall {
        id: RequestId::Integer(8),
        tool_name: name.into(),
        raw_arguments: args,
        raw_request_bytes: 0,
        accepts_event_stream: false,
    }
}
#[tokio::test]
async fn typed_and_raw_inspect_return_identical_session_and_id() {
    let gateway = service(Arc::default());
    let args = InspectArguments { target: target() };
    let raw = call(
        "provider_session_inspect",
        serde_json::value::to_raw_value(&args).unwrap(),
    );
    let token = CancellationToken::new();
    let Outcome::UnaryJson { body } = gateway
        .inspect(RequestId::Integer(8), args, token.clone())
        .await
    else {
        panic!("inspect failed")
    };
    assert!(token.is_cancelled());
    let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(doc["id"], 8);
    assert_eq!(
        doc["result"]["structuredContent"]["target"],
        json!(target())
    );
    assert!(
        matches!(gateway.dispatch_tool_call(raw,CancellationToken::new()).await,Outcome::UnaryJson{body:other} if other==body)
    );
}
#[tokio::test]
async fn dropping_a_pending_typed_call_cancels_the_child() {
    let gateway = service(Arc::default());
    let token = CancellationToken::new();
    let mut request = InspectArguments { target: target() };
    request.target.session_id = "pending".into();
    let mut pending = Box::pin(gateway.inspect(RequestId::Integer(1), request, token.clone()));
    assert!(poll!(&mut pending).is_pending());
    assert!(!token.is_cancelled());
    drop(pending);
    assert!(token.is_cancelled());
}
#[tokio::test]
async fn scope_precedes_accept_and_observation_limits() {
    let gateway = service(Arc::default());
    let mut args = observation();
    args.max_bytes = 0;
    args.target.endpoint.endpoint_id = "other".into();
    let request = call(
        "events_observe",
        serde_json::value::to_raw_value(&args).unwrap(),
    );
    assert!(matches!(
        gateway
            .dispatch_tool_call(request, CancellationToken::new())
            .await,
        Outcome::Refusal(EnvelopeCode::ScopeDenied)
    ));
    assert!(matches!(
        gateway
            .observe(RequestId::Integer(1), args, CancellationToken::new())
            .await,
        Outcome::Refusal(EnvelopeCode::ScopeDenied)
    ));
}
#[tokio::test]
async fn observe_requires_event_stream() {
    let request = call(
        "events_observe",
        serde_json::value::to_raw_value(&observation()).unwrap(),
    );
    assert!(matches!(
        service(Arc::default())
            .dispatch_tool_call(request, CancellationToken::new())
            .await,
        Outcome::Refusal(EnvelopeCode::InvalidFrame)
    ));
}
#[tokio::test]
async fn raw_arguments_are_a_lower_bound_even_when_caller_reports_zero() {
    for (tool, limit) in [
        ("gateway_stats", REQUEST_BYTES),
        ("session_command_submit", COMMAND_REQUEST_BYTES),
    ] {
        let request = call(
            tool,
            serde_json::value::to_raw_value(&"x".repeat(limit)).unwrap(),
        );
        assert!(matches!(
            service(Arc::default())
                .dispatch_tool_call(request, CancellationToken::new())
                .await,
            Outcome::Refusal(EnvelopeCode::FrameTooLarge)
        ));
    }
}
#[tokio::test]
async fn only_submit_may_cross_the_ordinary_limit() {
    for tool in ["session_command_submit", "session_command_interrupt"] {
        let mut request = call(tool, RawValue::from_string("{}".into()).unwrap());
        request.raw_request_bytes = REQUEST_BYTES + 1;
        let answer = service(Arc::default())
            .dispatch_tool_call(request, CancellationToken::new())
            .await;
        if tool == "session_command_submit" {
            assert!(matches!(
                answer,
                Outcome::Refusal(EnvelopeCode::InvalidFrame)
            ));
        } else {
            assert!(matches!(
                answer,
                Outcome::Refusal(EnvelopeCode::FrameTooLarge)
            ));
        }
    }
}
#[tokio::test]
async fn stream_owns_cancellation_and_skips_missed_ticks() {
    let clock = Arc::new(Clock::default());
    let gateway = service(clock.clone());
    let token = CancellationToken::new();
    let Outcome::Observation(mut frames) = gateway
        .observe(RequestId::Integer(7), observation(), token.clone())
        .await
    else {
        panic!("observe failed")
    };
    assert!(!token.is_cancelled());
    clock.0.send_replace(14999);
    assert!(poll!(frames.next()).is_pending());
    for millis in [15000, 47800, 60000] {
        clock.0.send_replace(millis);
        let Poll::Ready(Some(frame)) = poll!(frames.next()) else {
            panic!("missing tick at {millis}")
        };
        assert_eq!(frame.event, "heartbeat");
        assert_eq!(
            frame.json_data,
            json!({"serverTsMs":millis+1000}).to_string()
        );
        assert!(poll!(frames.next()).is_pending());
    }
    drop(frames);
    assert!(token.is_cancelled());
}
#[tokio::test]
async fn both_entry_points_share_sixteen_permits() {
    let gateway = service(Arc::default());
    let mut held = Vec::new();
    for i in 0..16 {
        let Outcome::Observation(stream) = gateway
            .observe(
                RequestId::Integer(i),
                observation(),
                CancellationToken::new(),
            )
            .await
        else {
            panic!("early refusal")
        };
        held.push(stream);
    }
    let mut request = call(
        "events_observe",
        serde_json::value::to_raw_value(&observation()).unwrap(),
    );
    request.accepts_event_stream = true;
    let Outcome::UnaryJson { body } = gateway
        .dispatch_tool_call(request, CancellationToken::new())
        .await
    else {
        panic!("excess stream admitted")
    };
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["result"]["structuredContent"]
            ["kind"],
        "unavailable"
    );
    drop(held.pop());
    assert!(matches!(
        gateway
            .observe(
                RequestId::Integer(1),
                observation(),
                CancellationToken::new()
            )
            .await,
        Outcome::Observation(_)
    ));
}
