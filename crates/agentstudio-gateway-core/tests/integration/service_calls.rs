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

use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, GatewayWaitingApproval},
    session_activity::Activity,
    session_list_wire::{SessionListReply, TitleFilter},
};
use agentstudio_gateway_core::{
    approvals::session_approval_source::{
        ApprovalDecision, ApprovalSourceError, SessionApprovalSource,
    },
    remote::central_session_list::{CentralListError, CentralSessionListSource},
};
use futures_util::future::BoxFuture;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Default)]
struct CentralCounter(Arc<AtomicUsize>);
impl CentralSessionListSource for CentralCounter {
    fn list<'a>(
        &'a self,
        _: Option<&'a TitleFilter>,
        _: CancellationToken,
    ) -> BoxFuture<'a, Result<SessionListReply, CentralListError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(CentralListError::Cancelled) })
    }
}
impl SessionApprovalSource for CentralCounter {
    fn list_waiting_approvals<'a>(
        &'a self,
        _: &'a SessionRef,
    ) -> BoxFuture<'a, Result<Vec<GatewayWaitingApproval>, ApprovalSourceError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(vec![]) })
    }
    fn decide_approval<'a>(
        &'a self,
        _: &'a SessionRef,
        _: ApprovalDecision,
    ) -> BoxFuture<'a, Result<ApprovalDecideReply, ApprovalSourceError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}
#[derive(Default)]
struct LocalReads(Arc<AtomicUsize>);
impl SessionSource for LocalReads {
    async fn local_activity(&self, target: SessionRef, _: CancellationToken) -> Activity {
        self.0.fetch_add(1, Ordering::SeqCst);
        match target.session_id.as_str() {
            "pending" => std::future::pending().await,
            "idle" => Activity::Idle,
            "refused" => Activity::Unknown,
            _ => Activity::Running {
                turn_id: "turn".into(),
                waiting: Some(2),
            },
        }
    }
    async fn inspect(&self, args: InspectArguments) -> Result<InspectResult, SessionSourceError> {
        Source.inspect(args).await
    }
    async fn observe(
        &self,
        args: ObserveArguments,
        token: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        Source.observe(args, token).await
    }
}
#[tokio::test]
async fn activity_checks_scope_per_target_without_calling_central_and_bounds_parallel_reads() {
    let clock = Arc::new(Clock::default());
    let central = CentralCounter::default();
    let local = LocalReads::default();
    let reads = local.0.clone();
    let gateway = GatewayService::new(
        local,
        GatewayScope::Endpoint(target().endpoint),
        ReadLimits::CANDIDATE,
        clock.clone(),
    )
    .with_central_session_list(central.clone())
    .with_approval_source(central.clone())
    .with_local_activity();
    let mut outside = target();
    outside.endpoint.endpoint_id = "other".into();
    let row = |id: &str| SessionRef {
        session_id: id.into(),
        ..target()
    };
    let request = |targets: Vec<SessionRef>| {
        call(
            "session_activity",
            serde_json::value::to_raw_value(&json!({"targets":targets})).unwrap(),
        )
    };
    let ask = |targets| gateway.dispatch_tool_call(request(targets), CancellationToken::new());
    assert!(matches!(
        ask(vec![target(); 9]).await,
        Outcome::Refusal(EnvelopeCode::InvalidFrame)
    ));
    let pending = ask(vec![
        outside,
        row("refused"),
        target(),
        row("idle"),
        row("pending"),
        row("pending"),
        target(),
    ]);
    tokio::pin!(pending);
    assert!(poll!(&mut pending).is_pending());
    assert_eq!(reads.load(Ordering::SeqCst), 5);
    clock.0.send_replace(4999);
    assert!(poll!(&mut pending).is_pending());
    clock.0.send_replace(5000);
    let Outcome::UnaryJson { body } = pending.await else {
        panic!("missing activity")
    };
    let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let rows = doc["result"]["structuredContent"]["rows"]
        .as_array()
        .unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["activity"]["state"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "unknown", "unknown", "running", "idle", "unknown", "unknown", "unknown"
        ]
    );
    assert_eq!(rows[2]["activity"]["waiting"], 2);
    assert_eq!(central.0.load(Ordering::SeqCst), 0);
    assert_eq!(reads.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn session_list_names_login_required_in_existing_unavailable_reply() {
    struct SignedOut;
    impl CentralSessionListSource for SignedOut {
        fn list<'a>(
            &'a self,
            _: Option<&'a TitleFilter>,
            _: CancellationToken,
        ) -> BoxFuture<'a, Result<SessionListReply, CentralListError>> {
            Box::pin(async { Err(CentralListError::Refused("login-required")) })
        }
    }
    let gateway = GatewayService::new(
        Source,
        GatewayScope::Endpoint(target().endpoint),
        ReadLimits::CANDIDATE,
        Arc::new(Clock::default()),
    )
    .with_central_session_list(SignedOut);
    let request = call(
        "session_list",
        serde_json::value::to_raw_value(&json!({})).unwrap(),
    );
    let Outcome::UnaryJson { body } = gateway
        .dispatch_tool_call(request, CancellationToken::new())
        .await
    else {
        panic!("missing list reply")
    };
    let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        reply["result"]["structuredContent"],
        json!({"mcpResult":"error","kind":"unavailable","message":"login-required"})
    );
}

#[tokio::test]
async fn invalid_recovery_page_is_refused_before_read_or_cache() {
    use agentstudio_gateway_contract::session_read_wire::{
        GatewayCounters, ORDINARY_PAGE_MESSAGE_LIMIT, PageSelector, ReadPageArguments,
        RecoveryObservation,
    };
    let gateway = GatewayService::new(
        Source,
        GatewayScope::Single(target()),
        ReadLimits::CANDIDATE,
        Arc::new(Clock::default()),
    );
    let valid = ReadPageArguments {
        target: target(),
        selector: PageSelector::Newest,
        message_limit: 10,
        max_bytes: 400 * 1024,
    };
    for page in [
        ReadPageArguments {
            target: SessionRef {
                session_id: "s-b".into(),
                ..target()
            },
            ..valid.clone()
        },
        ReadPageArguments {
            selector: PageSelector::OlderThan {
                pin_id: "pin".into(),
                before: DecimalPosition(9),
            },
            ..valid.clone()
        },
        ReadPageArguments {
            message_limit: 0,
            ..valid.clone()
        },
        ReadPageArguments {
            message_limit: ORDINARY_PAGE_MESSAGE_LIMIT + 1,
            ..valid.clone()
        },
        ReadPageArguments {
            max_bytes: 0,
            ..valid
        },
    ] {
        let recovery = RecoveryObservation {
            observe: observation(),
            page,
        };
        let mut request = call(
            "events_observe",
            serde_json::value::to_raw_value(&recovery).unwrap(),
        );
        request.accepts_event_stream = true;
        let answer = gateway
            .dispatch_tool_call(request, CancellationToken::new())
            .await;
        assert!(
            matches!(answer, Outcome::Refusal(EnvelopeCode::InvalidFrame)),
            "{:?}",
            recovery.page
        );
    }
    let stats = call(
        "gateway_stats",
        serde_json::value::to_raw_value(&json!({})).unwrap(),
    );
    let Outcome::UnaryJson { body } = gateway
        .dispatch_tool_call(stats, CancellationToken::new())
        .await
    else {
        panic!("missing stats")
    };
    let doc: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let counters: GatewayCounters =
        serde_json::from_value(doc["result"]["structuredContent"].clone()).unwrap();
    assert_eq!(counters.page_requests_total, 0);
    assert_eq!(counters.source_reads_total, 0);
    assert_eq!(counters.sessions_cached, 0);
}

#[tokio::test]
async fn directory_read_rejects_a_title_filter_before_listing() {
    let central = CentralCounter::default();
    let gateway = service(Arc::default()).with_central_session_list(central.clone());
    let arguments = json!({"directoryRead":"catchup","titleFilter":"daily"});
    let request = call(
        "session_list",
        serde_json::value::to_raw_value(&arguments).unwrap(),
    );
    let answer = gateway
        .dispatch_tool_call(request, CancellationToken::new())
        .await;
    assert!(matches!(
        answer,
        Outcome::Refusal(EnvelopeCode::InvalidFrame)
    ));
    assert_eq!(central.0.load(Ordering::SeqCst), 0);
}
