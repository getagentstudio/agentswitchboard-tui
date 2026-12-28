use crate::{SwitchboardTransport, route_backend::Backend};
use adapter_api::{
    client::Client,
    error::Error,
    generated::{ModelRef, SessionSwitchAgentInput, SessionSwitchModelInput, V2Event},
    transport::{Request, Response, Transport},
};
use agentstudio_test_support::ManualLinkClock;
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};
use std::sync::Arc;
use url::Url;

fn composer_transport() -> SwitchboardTransport {
    SwitchboardTransport::new(
        Arc::new(Backend::default()),
        Arc::new(ManualLinkClock::new()),
        Arc::new(|| panic!("selection must not start a gateway command")),
        Default::default(),
    )
    .unwrap()
}

#[tokio::test]
async fn generated_composer_calls_accept_only_the_unchanged_agent_and_model() {
    let client =
        Client::with_transport("http://switchboard.invalid", Arc::new(composer_transport()))
            .unwrap();
    let mut agent = SessionSwitchAgentInput {
        session_id: "ses_demo".into(),
        agent: "not known yet".into(),
    };
    let mut selection = SessionSwitchModelInput {
        session_id: "ses_demo".into(),
        model: ModelRef {
            provider_id: "switchboard".into(),
            id: "gateway".into(),
            variant: None,
        },
    };

    client.session_switch_agent(&agent).await.unwrap();
    client.session_switch_model(&selection).await.unwrap();

    agent.agent = "plan".into();
    assert!(matches!(
        client.session_switch_agent(&agent).await,
        Err(Error::UnexpectedStatus { status: 501 })
    ));
    for (provider, id, variant) in [
        ("openai", "gateway", None),
        ("switchboard", "other", None),
        ("switchboard", "gateway", Some("high")),
        ("switchboard", "gateway", Some("")),
    ] {
        selection.model = ModelRef {
            provider_id: provider.into(),
            id: id.into(),
            variant: variant.map(String::from),
        };
        assert!(matches!(
            client.session_switch_model(&selection).await,
            Err(Error::UnexpectedStatus { status: 501 })
        ));
    }
}

async fn post_session(
    transport: &SwitchboardTransport,
    route: &str,
    body: Option<&str>,
) -> Response {
    let url = Url::parse(&format!(
        "http://switchboard.invalid/api/session/ses_demo/{route}"
    ))
    .unwrap();
    transport
        .send(Request {
            method: "POST",
            url,
            headers: vec![],
            body: body.map(|text| text.to_owned().into()),
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn unchanged_selections_return_no_content_with_an_absent_or_null_variant() {
    let transport = composer_transport();
    for (route, body) in [
        ("agent", r#"{"agent":"not known yet"}"#),
        (
            "model",
            r#"{"model":{"id":"gateway","providerID":"switchboard"}}"#,
        ),
        (
            "model",
            r#"{"model":{"providerID":"switchboard","id":"gateway","variant":null}}"#,
        ),
    ] {
        let response = post_session(&transport, route, Some(body)).await;
        assert_eq!(response.status, 204);
        assert!(response.bytes().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn invalid_or_ambiguous_selections_keep_the_route_specific_refusal() {
    let transport = composer_transport();
    for route in ["agent", "model"] {
        for body in [
            None,
            Some("{}"),
            Some("{"),
            Some("null"),
            Some(r#"{"agent":"not known yet","extra":true}"#),
            Some(r#"{"agent":"plan","agent":"not known yet"}"#),
            Some(r#"{"model":{"id":"gateway"}}"#),
            Some(r#"{"model":{"id":"gateway","providerID":"switchboard","extra":true}}"#),
            Some(r#"{"model":{"id":"other","id":"gateway","providerID":"switchboard"}}"#),
            Some(r#"{"model":{"id":"gateway","providerID":"switchboard"},"variant":"high"}"#),
            Some(r#"{"model":["switchboard","gateway",null]}"#),
        ] {
            let response = post_session(&transport, route, body).await;
            assert_eq!(response.status, 501, "{route} {body:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
                json!({"error": format!("{route} selection unavailable")})
            );
        }
    }
}

async fn prompt_transport(mut backend: Backend) -> SwitchboardTransport {
    // Isolate the prompt response from user rows delivered by the observation stream.
    backend.observation = std::sync::Mutex::new(Some(stream::pending().boxed()));
    let transport = SwitchboardTransport::new(
        Arc::new(backend),
        Arc::new(ManualLinkClock::new()),
        Arc::new(|| "00000000-0000-7000-8000-000000000001".to_owned()),
        Default::default(),
    )
    .unwrap();
    assert!(transport.refresh_sessions().await);
    assert!(transport.open_session("ses_demo").await);
    transport
}

#[tokio::test]
async fn confirmed_prompt_acknowledges_and_retires_the_client_inbox_id() {
    let transport = prompt_transport(Backend::default()).await;
    let mut events = Box::pin(adapter_api::sse::events::<Value, _, _>(
        transport.event_stream().body,
        || {},
    ));
    assert_eq!(
        events.next().await.unwrap().unwrap()["type"],
        "server.connected"
    );

    let body = r#"{"id":"msg_client_1","text":"Verify prompt"}"#;
    let response = post_session(&transport, "prompt", Some(body)).await;
    assert_eq!(response.status, 200);
    let mut next = || {
        let frame = events
            .next()
            .now_or_never()
            .expect("missing inbox event")
            .unwrap()
            .unwrap();
        assert_eq!(frame["durable"]["aggregateID"], "ses_demo");
        assert_eq!(frame["data"]["sessionID"], "ses_demo");
        assert_eq!(frame["data"]["inboxID"], "msg_client_1");
        serde_json::from_value::<V2Event>(frame).unwrap()
    };
    let V2Event::SessionInboxEnqueued(enqueued) = next() else {
        panic!("expected the client alias to be acknowledged first");
    };
    assert_eq!(
        json!(enqueued.data.item),
        json!({
            "type": "user", "delivery": "steer", "payload": {"text": "Verify prompt"}
        })
    );
    assert!(matches!(next(), V2Event::SessionInboxCancelled(_)));
    assert!(events.next().now_or_never().is_none());
}

#[tokio::test]
async fn unconfirmed_or_unaliased_prompts_emit_no_inbox_cleanup() {
    use agentstudio_gateway_contract::session_command_wire::{
        CommandRefusalCause, SessionCommandOutcome,
    };
    let refused = SessionCommandOutcome::Refused {
        reason: CommandRefusalCause::NotAdmitted,
    };
    let with_id = r#"{"id":"msg_client_2","text":"Verify prompt"}"#;
    for (backend, body, status) in [
        (
            Backend {
                command_reply: Some((refused, None)),
                ..Default::default()
            },
            with_id,
            409,
        ),
        (
            Backend {
                fail: true.into(),
                ..Default::default()
            },
            with_id,
            502,
        ),
        (Backend::default(), r#"{"text":"Verify prompt"}"#, 200),
    ] {
        let transport = prompt_transport(backend).await;
        let mut events = transport.event_stream().body;
        let connected = events.next().await.unwrap().unwrap();
        assert!(
            std::str::from_utf8(&connected)
                .unwrap()
                .contains("server.connected")
        );
        let response = post_session(&transport, "prompt", Some(body)).await;
        assert_eq!(response.status, status);
        assert!(
            events.next().now_or_never().is_none(),
            "unexpected event for {status}"
        );
    }
}

#[test]
fn absent_sources_only_share_empty_wire_answers_in_the_joined_load() {
    use super::{Answer, Capability as C, Route, declaration, route};
    for (path, cap, expected) in [
        ("integration", C::Integrations, 200),
        ("mcp", C::ToolServers, 200),
        ("mcp/resource", C::ToolResources, 200),
        ("reference", C::References, 200),
        ("shell", C::Shell, 200),
        ("experimental/job", C::Automations, 501),
        ("pty/ticket", C::RemoteTerminal, 403),
        ("missing", C::Unknown, 404),
    ] {
        let url = format!("/api/{path}");
        assert!(matches!(declaration("GET",&url),Answer::NotServed(actual) if actual==cap));
        assert!(matches!(cap.declaration(),Answer::NotServed(actual) if actual==cap));
        let Route::Static(reply) = route("GET", &url) else {
            panic!("missing route {path}")
        };
        assert_eq!(reply.status, expected, "{path}");
        let body: Value =
            serde_json::from_slice(&reply.bytes().now_or_never().unwrap().unwrap()).unwrap();
        if expected == 200 {
            assert_eq!(
                body["data"],
                if cap == C::ToolResources {
                    json!({"resources":[],"templates":[]})
                } else {
                    json!([])
                }
            );
        } else {
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty())
            );
        }
    }
}

#[test]
fn route_sources_and_protocol_reasons_are_explicit() {
    use super::{Answer, declaration};
    for (method, paths) in [
        (
            "GET",
            "project fs/find switchboard/folder session session/active session/id session/id/message session/id/message/msg session/id/inbox event form permission/request agent model model/default provider command skill",
        ),
        (
            "POST",
            "session switchboard/folder session/id/fork session/id/compact session/id/reopen session/id/close session/id/archive session/id/view session/id/agent session/id/model session/id/command session/id/prompt session/id/form/request/reply",
        ),
        ("PATCH", "session/id/inbox/entry session/id"),
        ("DELETE", "session/id/inbox/entry session/id/form/request"),
    ] {
        for path in paths.split_whitespace() {
            assert!(
                matches!(
                    declaration(method, &format!("/api/{path}")),
                    Answer::Served(_)
                ),
                "{method} {path}"
            );
        }
    }
    for (method, paths) in [
        (
            "GET",
            "info location config vcs plugin experimental/migration/v1",
        ),
        (
            "POST",
            "session/id/abort session/id/interrupt session/id/permission/request/reply session/id/revert/stage session/id/revert/commit rpc/opencode.goal/get",
        ),
        ("DELETE", "session/id/revert"),
    ] {
        for path in paths.split_whitespace() {
            assert!(
                matches!(declaration(method,&format!("/api/{path}")),Answer::ProtocolFact(reason,_) if !reason.is_empty()),
                "{method} {path}"
            );
        }
    }
}

#[tokio::test]
async fn unread_start_options_keep_their_failure_and_the_directory() {
    let backend=Backend{
directory:Some(serde_json::from_value(json!({"sessions":[{
"machineId":"desktop","sessionId":"ses_demo","title":"Notes","workspaceId":"01938a3e-7c2d-7a11-8b22-334455667741",
"endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}
}]})).unwrap()),
..Default::default()
};
    let (transport, backend) = crate::opencode_transport::tests::setup_with_backend(backend);
    assert!(transport.refresh_sessions().await);
    backend
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let reply = transport
        .send(Request {
            method: "GET",
            url: Url::parse("http://switchboard.invalid/api/agent").unwrap(),
            headers: vec![],
            body: None,
        })
        .await
        .unwrap();
    assert_eq!(reply.status, 400);
    let body: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    let reason = transport.catalog_notice().unwrap();
    assert!(!reason.is_empty());
    assert_eq!(body["message"], reason);
    assert!(body.get("data").is_none());
    assert_eq!(
        transport.session_machine("ses_demo").as_deref(),
        Some("desktop")
    );
}

#[test]
fn side_chat_routes_follow_the_command_declaration() {
    use super::{Answer, Capability, declaration};
    for (method, path) in [
        ("POST", "/api/session/id/side-chat"),
        ("DELETE", "/api/session/id/side-chat/chat"),
    ] {
        assert!(matches!(
            declaration(method, path),
            Answer::NotServed(Capability::SideChat)
        ));
    }
}
