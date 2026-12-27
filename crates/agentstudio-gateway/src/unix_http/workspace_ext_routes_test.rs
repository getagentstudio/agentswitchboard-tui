use super::{GatewayResponse, http_response_encoding::into_http};
use crate::session::{
    gateway_scope::GatewayScope, session_workspace_ext::SessionWorkspaceExtSource,
};
use agentstudio_gateway_contract::session_contract::{
    InspectArguments, InspectResult, ObserveArguments,
};
use agentstudio_gateway_contract::{
    local_gateway_wire::{EnvelopeCode, RequestId},
    session_commands_ext_wire::{ClientTool, SessionCreateArguments, SessionCreateReply},
};
use agentstudio_gateway_core::{
    service::{GatewayService, GatewayToolCall},
    session::{
        page_service::ReadLimits,
        session_source::{ObservationStream, SessionSource, SessionSourceError},
    },
};
use tokio_util::sync::CancellationToken;
struct CapabilitySource {
    structured: bool,
}
impl SessionSource for CapabilitySource {
    fn supports_structured_staging(&self) -> bool {
        self.structured
    }
    async fn inspect(&self, _: InspectArguments) -> Result<InspectResult, SessionSourceError> {
        Err(SessionSourceError::Unavailable)
    }
    async fn observe(
        &self,
        _: ObserveArguments,
        _: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        Err(SessionSourceError::Unavailable)
    }
}
async fn answer_workspace_tool<E: SessionWorkspaceExtSource + Clone + 'static>(
    tool: &str,
    args: &str,
    scope: &GatewayScope,
    source: Option<&E>,
    structured: bool,
    id: RequestId,
    cancel: CancellationToken,
) -> GatewayResponse {
    let mut service = GatewayService::new(
        CapabilitySource { structured },
        scope.clone(),
        ReadLimits::CANDIDATE,
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(0)),
    );
    if let Some(extension) = source {
        service = service.with_workspace_ext_source(extension.clone());
    }
    let request = GatewayToolCall {
        id,
        tool_name: tool.into(),
        raw_request_bytes: args.len(),
        raw_arguments: serde_json::value::RawValue::from_string(args.into()).unwrap(),
        accepts_event_stream: false,
    };
    into_http(service.dispatch_tool_call(request, cancel).await)
}

use crate::fixture::{
    fixture_session_source::{FixtureSessionSource, fixture_target},
    fixture_workspace_ext::FixtureWorkspaceExt,
};

use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;

async fn call(
    tool: &str,
    args: Value,
    ext: Option<&FixtureWorkspaceExt>,
    structured: bool,
) -> (u16, Value) {
    let reply = answer_workspace_tool(
        tool,
        &args.to_string(),
        &GatewayScope::Endpoint(fixture_target().endpoint),
        ext,
        structured,
        RequestId::Integer(1),
        CancellationToken::new(),
    )
    .await;
    let status = reply.status().as_u16();
    let body = reply.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body).unwrap();
    (status, body["result"]["structuredContent"].clone())
}

#[tokio::test]
async fn missing_extension_never_reports_support_or_local_files() {
    let (status, cap) = call(
        "session_capabilities",
        json!({"target":fixture_target()}),
        None,
        false,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(cap["kind"], "unavailable");
    let (_, files) = call(
        "session_files_find",
        json!({"target":fixture_target(),"kind":"any","query":"","limit":40}),
        None,
        false,
    )
    .await;
    assert_eq!(files["kind"], "unavailable");
}

#[tokio::test]
async fn scope_and_driver_override_an_extensions_claim() {
    let fixture = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(0)),
    )
    .unwrap();
    let mut target = fixture_target();
    for enabled in [false, true] {
        let (_, reply) = call(
            "session_capabilities",
            json!({"target":target}),
            Some(&fixture),
            enabled,
        )
        .await;
        assert_eq!(reply["can"]["attach"]["yes"], true);
        assert!(reply.get("supportsStructuredStaging").is_none());
    }
    target.endpoint.endpoint_id = "other".into();
    assert_eq!(
        call(
            "session_capabilities",
            json!({"target":target}),
            Some(&fixture),
            true
        )
        .await
        .0,
        403
    );
    assert_eq!(
        call(
            "session_files_find",
            json!({"target":target,"limit":1,"kind":"any","query":""}),
            Some(&fixture),
            true
        )
        .await
        .0,
        403
    );
}

fn valid_create_arguments() -> Value {
    json!({
        "operationId": "01938a3e-7c2d-7a11-8b22-334455667742",
        "targetMachineId": "01938a3e-7c2d-7a11-8b22-334455667741",
        "endpoint": fixture_target().endpoint,
        "agentProgram": "claude",
        "workingDirectory": "/workspace/demo",
        "access": "writeRestricted",
        "mode": "code",
        "workRoots": [],
        "delegate": false
    })
}

#[tokio::test]
async fn create_checks_identity_access_and_paths_before_dispatch() {
    let valid = valid_create_arguments();
    assert_eq!(
        call("session_create", valid.clone(), None, false).await.1["reason"],
        "capabilityUnavailable"
    );
    for (field, value) in [
        ("delegate", json!(true)),
        ("operationId", json!("01938A3E-7c2d-7a11-8b22-334455667742")),
        ("workspaceId", json!("01938a3e-7c2d-4a11-8b22-334455667742")),
        ("targetMachineId", json!("bad")),
        ("mode", json!(" BYPASS_PERMISSIONS ")),
        ("mode", json!("a".repeat(129))),
        ("workingDirectory", json!("relative")),
        ("workingDirectory", json!("/tmp/../etc")),
        ("workRoots", json!(["/x/../y"])),
        ("workRoots", json!(vec!["/x"; 65])),
        ("model", json!("\0")),
    ] {
        let mut args = valid.clone();
        args[field] = value;
        assert_eq!(
            call("session_create", args, None, false).await.1["reason"],
            "invalidArguments",
            "{field}"
        );
    }
    let mut other = valid;
    other["endpoint"]["endpointId"] = json!("other");
    assert_eq!(call("session_create", other, None, false).await.0, 403);
}

#[tokio::test]
async fn file_queries_count_bytes_and_bound_results() {
    for (query, limit, expected) in [
        ("é".repeat(128), 100, "capabilityUnavailable"),
        ("a".into(), 0, "invalidArguments"),
        ("a".into(), 101, "invalidArguments"),
        ("é".repeat(129), 1, "invalidArguments"),
        ("\0".into(), 1, "invalidArguments"),
    ] {
        let (status, answer) = call(
            "session_files_find",
            json!({"target":fixture_target(),"kind":"any","query":query,"limit":limit}),
            None,
            false,
        )
        .await;
        if expected == "invalidArguments" {
            assert_eq!(status, 400);
        } else {
            assert_eq!(answer["kind"], "unavailable");
        }
    }
}

#[derive(Clone, Debug)]
enum InvalidReply {
    ForeignTarget,
    ForeignProvider,
    WrongUuidVersion,
    TooManyEntries,
    ParentPath,
}

impl SessionWorkspaceExtSource for InvalidReply {
    fn create_session(
        &self,
        args: SessionCreateArguments,
        _: CancellationToken,
    ) -> BoxFuture<'_, SessionCreateReply> {
        let mut target = fixture_target();
        let mut provider_endpoint = args.endpoint;
        let mut central_session_id = "01938a3e-7c2d-7a11-8b22-334455667743";
        match self {
            Self::ForeignTarget => target.endpoint.endpoint_id = "other".into(),
            Self::ForeignProvider => provider_endpoint.endpoint_id = "other".into(),
            Self::WrongUuidVersion => central_session_id = "01938a3e-7c2d-4a11-8b22-334455667743",
            Self::TooManyEntries | Self::ParentPath => panic!("unexpected create"),
        }
        Box::pin(async move {
            SessionCreateReply::Created {
                target,
                provider_endpoint,
                central_session_id: central_session_id.into(),
            }
        })
    }

    fn client_tool(
        &self,
        tool: ClientTool,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Value, SessionSourceError>> {
        let ClientTool::SessionFilesFind { limit, .. } = tool else {
            panic!("expected files")
        };
        let entries = match self {
            Self::TooManyEntries => (0..=limit)
                .map(|i| json!({"path":format!("src/{i}"),"kind":"file"}))
                .collect::<Vec<_>>(),
            Self::ParentPath => vec![json!({"path":"../secret","kind":"file"})],
            _ => panic!("unexpected search"),
        };
        Box::pin(async move { Ok(json!({"entries":entries,"truncated":false})) })
    }
}

async fn assert_envelope(reply: GatewayResponse, status: u16, code: EnvelopeCode) {
    assert_eq!(reply.status().as_u16(), status);
    let bytes = reply.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["envelopeError"]["code"], json!(code));
    assert!(body.get("result").is_none());
}

#[tokio::test]
async fn single_session_scope_denies_create_before_decoding_the_arguments() {
    let response = answer_workspace_tool(
        "session_create",
        "{}",
        &GatewayScope::Single(fixture_target()),
        None::<&InvalidReply>,
        false,
        RequestId::Integer(1),
        CancellationToken::new(),
    )
    .await;
    assert_envelope(response, 403, EnvelopeCode::ScopeDenied).await;
}

#[tokio::test]
async fn created_session_must_match_both_endpoints_and_have_a_v7_central_id() {
    let scope = GatewayScope::Endpoint(fixture_target().endpoint);
    let args = valid_create_arguments().to_string();
    for source in [
        InvalidReply::ForeignTarget,
        InvalidReply::ForeignProvider,
        InvalidReply::WrongUuidVersion,
    ] {
        let response = answer_workspace_tool(
            "session_create",
            &args,
            &scope,
            Some(&source),
            false,
            RequestId::Integer(1),
            CancellationToken::new(),
        )
        .await;
        assert_envelope(response, 502, EnvelopeCode::ProtocolError).await;
    }
}

#[tokio::test]
async fn file_search_rejects_excess_entries_and_parent_paths_in_source_replies() {
    let scope = GatewayScope::Endpoint(fixture_target().endpoint);
    let args = json!({"target":fixture_target(),"kind":"any","query":"","limit":1}).to_string();
    for source in [InvalidReply::TooManyEntries, InvalidReply::ParentPath] {
        let response = answer_workspace_tool(
            "session_files_find",
            &args,
            &scope,
            Some(&source),
            false,
            RequestId::Integer(1),
            CancellationToken::new(),
        )
        .await;
        assert_envelope(response, 502, EnvelopeCode::ProtocolError).await;
    }
}

#[tokio::test]
async fn creating_from_the_second_catalog_registers_a_searchable_session() {
    let fixture = FixtureWorkspaceExt::new(
        Arc::new(FixtureSessionSource::default()),
        Arc::new(agentstudio_link_quiche::ManualLinkClock::at_unix_ms(0)),
    )
    .unwrap();
    let mut target = fixture_target();
    target.session_id = "ses_fixture_second".into();
    let (_, catalog) = call(
        "session_capabilities",
        json!({"target":target}),
        Some(&fixture),
        true,
    )
    .await;
    let row = fixture
        .list_sessions(None)
        .sessions
        .into_iter()
        .find(|r| r.session_id == target.session_id)
        .unwrap();
    let (_, options) = call(
        "session_start_options",
        json!({"endpoint":target.endpoint,"workspaceId":row.workspace_id}),
        Some(&fixture),
        true,
    )
    .await;
    let arguments = json!({"operationId":"01938a3e-7c2d-7a11-8b22-334455667742","targetMachineId":row.machine_id,"workspaceId":row.workspace_id,"endpoint":options["agents"][0]["endpoint"],"agentProgram":catalog["agentProgram"],"workingDirectory":catalog["workingDirectory"],"access":"writeRestricted","mode":catalog["current"]["mode"],"workRoots":[],"delegate":false});
    let (status, created) = call("session_create", arguments, Some(&fixture), true).await;
    assert_eq!(status, 200);
    assert_eq!(created["status"], "created");
    let child = &created["target"];
    assert_ne!(child["sessionId"], target.session_id);
    let (_, child_catalog) = call(
        "session_capabilities",
        json!({"target":child}),
        Some(&fixture),
        true,
    )
    .await;
    assert_eq!(
        fixture
            .list_sessions(None)
            .sessions
            .into_iter()
            .find(|r| r.session_id == child["sessionId"].as_str().unwrap())
            .unwrap()
            .workspace_id
            .unwrap(),
        "01938a3e-7c2d-7a11-8b22-334455667756"
    );
    assert_eq!(
        child_catalog["workingDirectory"],
        catalog["workingDirectory"]
    );
    let (_, answer) = call(
        "session_files_find",
        json!({"target":child,"kind":"any","query":"main","limit":1}),
        Some(&fixture),
        true,
    )
    .await;
    assert_eq!(
        answer,
        json!({"entries":[{"path":"src/main.rs","kind":"file"}],"truncated":false})
    );
}
