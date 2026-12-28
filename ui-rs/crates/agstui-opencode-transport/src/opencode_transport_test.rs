use super::{
    Arc, AtomicU64, Auth, Ordering, Request, Response, SwitchboardTransport, Transport, Url, Value,
    json,
};
use crate::{RefusingClientMcpConnector, RefusingPtyConnector, route_backend::Backend};
use adapter_api::{
    client::Client,
    client_mcp,
    generated::{SessionPromptInput, V2Event},
    pty,
};
use agentstudio_test_support::ManualLinkClock;
use futures_util::StreamExt;
use std::time::Duration;

pub(crate) fn setup() -> (SwitchboardTransport, Arc<Backend>) {
    setup_with_backend(Backend::default())
}

pub(crate) fn setup_with_backend(backend: Backend) -> (SwitchboardTransport, Arc<Backend>) {
    let backend = Arc::new(backend);
    let serial = AtomicU64::new(0);
    let ids = move || {
        format!(
            "00000000-0000-7000-8000-{:012x}",
            serial.fetch_add(1, Ordering::SeqCst)
        )
    };
    (
        SwitchboardTransport::new(
            backend.clone(),
            Arc::new(ManualLinkClock::new()),
            Arc::new(ids),
            Default::default(),
        )
        .unwrap(),
        backend,
    )
}
pub(crate) async fn send(t: &SwitchboardTransport, path: &str, input: Option<Value>) -> Response {
    let method = if input.is_some() { "POST" } else { "GET" };
    let url = Url::parse(&format!("http://switchboard.invalid/api/{path}")).unwrap();
    t.send(Request {
        url,
        method,
        headers: vec![],
        body: input.map(|s| s.to_string().into()),
    })
    .await
    .unwrap()
}
pub(crate) async fn get(t: &SwitchboardTransport, path: &str) -> Value {
    let response = send(t, path, None).await;
    assert_eq!(response.status, 200, "{path}");
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}
pub(crate) async fn event(response: &mut Response, kind: &str) -> Value {
    let bytes = response.body.next().await.unwrap().unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    let value: Value = serde_json::from_str(text.strip_prefix("data: ").unwrap().trim()).unwrap();
    assert_eq!(value["type"], kind);
    if !kind.starts_with("switchboard.") {
        assert_eq!(
            serde_json::from_value::<V2Event>(value.clone())
                .unwrap()
                .tag(),
            kind
        );
    }
    value
}
pub(crate) async fn open(t: &SwitchboardTransport) {
    assert_eq!(get(t, "session").await["partial"], true);
    assert!(t.open_session("ses_demo").await);
    assert_eq!(get(t, "session/ses_demo").await["data"]["id"], "ses_demo");
    assert_eq!(get(t, "session/ses_demo/message").await["data"], json!([]));
}

#[path = "opencode_transport_focus_test.rs"]
mod focus_tests;

#[path = "opencode_transport_paging_test.rs"]
mod paging_tests;

#[tokio::test]
async fn quiet_home_and_attached_streams_keep_the_same_decoder_active() {
    for attached in [false, true] {
        let (mut t, backend) = setup();
        let clock = Arc::new(ManualLinkClock::new());
        t.clock = clock.clone();
        if attached {
            *backend.observation.lock().unwrap() = Some(futures_util::stream::pending().boxed());
            open(&t).await;
        }
        let response = send(&t, "event", None).await;
        assert_eq!(response.status, 200);
        let activity = Arc::new(AtomicU64::new(0));
        let counter = activity.clone();
        let body = response.body.enumerate().map(|(index, chunk)| {
            if (1..=4).contains(&index) {
                assert_eq!(chunk.as_ref().unwrap().as_ref(), b": keepalive\n\n");
            }
            chunk
        });
        let mut decoded = Box::pin(adapter_api::sse::events::<V2Event, _, _>(body, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(
            decoded.next().await.unwrap().unwrap().tag(),
            "server.connected"
        );
        for tick in 1..=4 {
            clock.advance(Duration::from_secs(14));
            assert!(futures_util::poll!(decoded.next()).is_pending());
            assert_eq!(activity.load(Ordering::SeqCst), tick);
            clock.advance(Duration::from_secs(1));
            assert!(futures_util::poll!(decoded.next()).is_pending());
            assert_eq!(
                activity.load(Ordering::SeqCst),
                tick + 1,
                "attached={attached}"
            );
        }
        t.emit("server.connected", json!({}));
        assert_eq!(
            decoded.next().await.unwrap().unwrap().tag(),
            "server.connected"
        );
        assert_eq!(activity.load(Ordering::SeqCst), 6);
    }
}

#[tokio::test]
async fn real_event_restarts_the_keepalive_interval() {
    use futures_util::FutureExt;
    let (mut t, _) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    assert!(futures_util::poll!(events.body.next()).is_pending());
    clock.advance(Duration::from_secs(10));
    get(&t, "session").await;
    event(&mut events, "switchboard.sessions.updated").await;
    for seconds in [5, 9] {
        clock.advance(Duration::from_secs(seconds));
        assert!(futures_util::poll!(events.body.next()).is_pending());
    }
    clock.advance(Duration::from_secs(1));
    let comment = events
        .body
        .next()
        .now_or_never()
        .expect("keepalive due at 25s");
    assert_eq!(comment.unwrap().unwrap().as_ref(), b": keepalive\n\n");
}

#[tokio::test]
async fn overlapping_approval_and_form_refreshes_publish_only_the_question_to_opencode() {
    let (t, backend) = setup_with_backend(Backend {
        first_approval_release: Some(Default::default()),
        observation: std::sync::Mutex::new(Some(futures_util::stream::pending().boxed())),
        ..Default::default()
    });
    open(&t).await;
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    let mut pair = Box::pin(async {
        tokio::join!(send(&t, "permission/request", None), send(&t, "form", None))
    });
    assert!(futures_util::poll!(&mut pair).is_pending());
    backend
        .first_approval_release
        .as_ref()
        .unwrap()
        .notify_one();
    let (permission, form) = pair.await;
    for (response, ids) in [(permission, vec![]), (form, vec!["frm_demo"])] {
        assert_eq!(response.status, 200, "{ids:?}");
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        let rows = body["data"].as_array().unwrap();
        assert_eq!(rows.iter().map(|row| &row["id"]).collect::<Vec<_>>(), ids);
    }
    // The approval dialog reads the whole request from the core.
    t.with_driving_core(|core| {
        let slot = core.approvals(core.active_focus().unwrap()).unwrap();
        let items = slot.fresh_items().unwrap();
        assert!(items.iter().any(|item| item.request_id() == "per_demo"));
    });
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        event(&mut events, "form.created").await["data"]["form"]["id"],
        "frm_demo"
    );
}

#[tokio::test]
async fn changing_focus_rejects_in_flight_and_queued_approval_reads() {
    let (t, backend) = setup_with_backend(Backend {
        first_approval_release: Some(Default::default()),
        extra_sessions: 1,
        ..Default::default()
    });
    open(&t).await;
    let mut pair = Box::pin(async {
        tokio::join!(send(&t, "permission/request", None), send(&t, "form", None))
    });
    assert!(futures_util::poll!(&mut pair).is_pending());
    assert!(t.open_session("ses_1").await);
    backend
        .first_approval_release
        .as_ref()
        .unwrap()
        .notify_one();
    let (permission, form) = pair.await;
    for response in [permission, form] {
        assert_eq!(response.status, 409);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
            json!({"error":"session changed"})
        );
    }
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn detaching_and_reopening_same_session_rejects_in_flight_and_queued_approval_reads() {
    let (t, backend) = setup_with_backend(Backend {
        first_approval_release: Some(Default::default()),
        ..Default::default()
    });
    open(&t).await;
    let mut pair = Box::pin(async {
        tokio::join!(send(&t, "permission/request", None), send(&t, "form", None))
    });
    assert!(futures_util::poll!(&mut pair).is_pending());
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 1);

    t.detach();
    assert!(t.open_session("ses_demo").await);
    backend
        .first_approval_release
        .as_ref()
        .unwrap()
        .notify_one();

    let (permission, form) = pair.await;
    for (route, response) in [("permission/request", permission), ("form", form)] {
        assert_eq!(response.status, 409, "{route}");
        assert_eq!(
            serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
            json!({"error":"session changed"}),
            "{route}"
        );
    }
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn composer_catalog_selects_one_available_switchboard_model() {
    use adapter_api::generated::{AgentInfoMode, ModelInfoStatus, ProviderInfoActivation};

    let (transport, _) = setup();
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(transport)).unwrap();
    let agents = client.agent_list(&Default::default()).await.unwrap();
    let providers = client.provider_list(&Default::default()).await.unwrap();
    let models = client.model_list(&Default::default()).await.unwrap();
    let default = client.model_default(&Default::default()).await.unwrap();

    let ([agent], [provider], [model]) = (
        agents.data.as_slice(),
        providers.data.as_slice(),
        models.data.as_slice(),
    ) else {
        panic!("expected a single agent, provider and model");
    };
    assert_eq!(agent.id.as_str(), "not known yet");
    assert_eq!(provider.name, "not known yet");
    assert_eq!(model.name, "not known yet");
    let info = client.server_info().await.unwrap();
    assert_eq!(info.pid, i64::from(std::process::id()));
    assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(agent.mode, AgentInfoMode::Primary);
    assert!(!agent.hidden);
    let selected = agent.model.as_ref().expect("missing agent default");
    assert_eq!(selected.provider_id.as_str(), "switchboard");
    assert_eq!(selected.id, "gateway");
    assert_eq!(provider.activation, ProviderInfoActivation::Auto);
    assert_eq!(provider.id, selected.provider_id);
    assert_eq!(model.provider_id, provider.id);
    assert_eq!(model.id, selected.id);
    assert_eq!(model.model_id, selected.id);
    assert_eq!(model.status, ModelInfoStatus::Active);
    assert!(model.enabled);
    assert_eq!(default.data.as_ref(), Some(model));
}

#[tokio::test]
async fn stock_catalogs_decode_and_out_of_band_connectors_refuse() {
    let (t, _) = setup();
    let url = Url::parse("https://example.org/pty?auth_token=ignored").unwrap();
    let (origin, auth) = t.endpoint(url.clone(), Some(&Auth::password("unused")));
    assert_eq!(origin.as_str(), "http://switchboard.invalid/");
    assert!(auth.is_none());
    assert_eq!(t.route(url.clone()), origin);
    assert!(
        client_mcp::Connector::open(&RefusingClientMcpConnector, url.clone(), vec![])
            .await
            .is_err()
    );
    assert!(
        pty::Connector::open(&RefusingPtyConnector, url)
            .await
            .is_err()
    );
    let client = Client::with_transport(origin.as_str(), Arc::new(t.clone())).unwrap();
    assert_eq!(
        client
            .server_info()
            .await
            .unwrap()
            .capabilities
            .unwrap()
            .persistent_pty,
        Some(false)
    );
    client.location_get(&Default::default()).await.unwrap();
    client.command_list(&Default::default()).await.unwrap();
    client.config_get(&Default::default()).await.unwrap();
    assert!(client.project_list(&Default::default()).await.is_err());
    client.vcs_get(&Default::default()).await.unwrap();
    client.plugin_list(&Default::default()).await.unwrap();
    client.skill_list(&Default::default()).await.unwrap();
    client.shell_list(&Default::default()).await.unwrap();
    client.mcp_list(&Default::default()).await.unwrap();
    client
        .mcp_resource_catalog(&Default::default())
        .await
        .unwrap();
    client.reference_list(&Default::default()).await.unwrap();
    client.integration_list(&Default::default()).await.unwrap();
    assert!(
        client
            .experimental_job_list(&Default::default())
            .await
            .is_err()
    );
    assert_eq!(
        json!(client.experimental_migration_v1_status().await.unwrap()),
        json!({"status":"completed"})
    );
    client.session_active().await.unwrap();
    client
        .session_inbox_list(&adapter_api::generated::SessionInboxListInput {
            session_id: "ses_demo".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        send(&t, "rpc/opencode.goal/get", Some(json!({})))
            .await
            .status,
        200
    );
    for (path, status) in [
        ("pty/ticket", 403),
        ("session/ses_demo/model", 501),
        ("session/ses_demo/surprise", 404),
    ] {
        assert_eq!(send(&t, path, Some(json!({}))).await.status, status);
    }
}

#[path = "session_actions_test.rs"]
mod action_tests;

#[tokio::test]
async fn event_updates_and_real_decisions_are_coupled_to_their_outcomes() {
    let (t, backend) = setup();
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    open(&t).await;
    event(&mut events, "switchboard.sessions.updated").await;
    event(&mut events, "switchboard.turn.changed").await;
    // OpenCode marks the session working for OSC 7501.
    event(&mut events, "session.execution.started").await;
    let item = event(&mut events, "session.inbox.enqueued").await;
    assert_eq!(item["data"]["item"]["payload"]["text"], "new text");
    let delivered = event(&mut events, "session.inbox.delivered").await;
    assert_eq!(delivered["data"]["inboxID"], "saved:h:item:m2");
    assert_eq!(
        event(&mut events, "session.text.delta").await["data"]["delta"],
        "live"
    );
    assert_eq!(
        event(&mut events, "session.text.delta").await["data"]["delta"],
        " text"
    );
    assert_eq!(get(&t, "permission/request").await["data"], json!([]));
    assert_eq!(get(&t, "form").await["data"][0]["id"], "frm_demo");
    event(&mut events, "form.created").await;
    let permission = "session/ses_demo/permission/per_demo/reply";
    let form = "session/ses_demo/form/frm_demo/reply";
    for decision in ["once", "always", "reject"] {
        let refused = send(&t, permission, Some(json!({"decision":decision}))).await;
        assert_eq!(refused.status, 409);
        let body: Value = serde_json::from_slice(&refused.bytes().await.unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"error":"decide this request in the approval dialog"})
        );
    }
    assert!(backend.answers.lock().unwrap().is_empty());
    backend.fail.store(true, Ordering::SeqCst);
    for (path, input) in [
        ("session/ses_demo/prompt", json!({"text":"draft"})),
        (form, json!({"answer":{"2":"test"}})),
    ] {
        assert_eq!(send(&t, path, Some(input)).await.status, 502, "{path}");
    }
    let target = t.lock().focused.clone().unwrap();
    t.interrupt_turn(&target, "turn-a").await;
    assert_eq!(backend.commands.lock().unwrap().len(), 2);
    assert_eq!(t.with_driving_core(|c| c.pending_decisions().len()), 1);
    backend.fail.store(false, Ordering::SeqCst);
    assert_eq!(
        send(&t, form, Some(json!({"answer":{"2":"test"}})))
            .await
            .status,
        204
    );
    event(&mut events, "form.replied").await;
    {
        let answers = backend.answers.lock().unwrap();
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[0], answers[1]);
    }
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(t)).unwrap();
    let prompt = SessionPromptInput {
        session_id: "ses_demo".into(),
        text: "sent".into(),
        ..Default::default()
    };
    // The interrupt above is still unresolved on turn-a.
    *backend.next_prompt_action.lock().unwrap() = Some("queuePrompt");
    let reply = client.session_prompt(&prompt).await.unwrap();
    assert_eq!(
        backend.commands.lock().unwrap()[2].request["action"]["kind"],
        "queuePrompt"
    );
    assert_eq!(reply.payload.text, "sent");
    assert_eq!(
        backend.commands.lock().unwrap()[2].request["action"]["parts"][0]["text"],
        "sent"
    );
}
#[tokio::test]
async fn unconfirmed_commands_never_acknowledge_a_prompt_or_interrupt() {
    use agentstudio_gateway_contract::session_command_wire::{
        CommandRefusalCause, SessionCommandOutcome, UnknownCommandCause,
    };

    for (outcome, router_reply) in [
        (
            SessionCommandOutcome::Refused {
                reason: CommandRefusalCause::NotAdmitted,
            },
            None,
        ),
        (
            SessionCommandOutcome::Unknown {
                cause: UnknownCommandCause::LinkDropped,
            },
            None,
        ),
        (
            SessionCommandOutcome::OnRecord { receipt: 7 },
            Some(json!({"kind":"answered","ending":{"kind":"refused","reason":"turnEnded"}})),
        ),
    ] {
        let (transport, backend) = setup_with_backend(Backend {
            command_reply: Some((outcome.clone(), router_reply.clone())),
            ..Default::default()
        });
        let mut events = send(&transport, "event", None).await;
        event(&mut events, "server.connected").await;
        open(&transport).await;
        event(&mut events, "switchboard.sessions.updated").await;
        event(&mut events, "switchboard.turn.changed").await;
        {
            let (path, input) = ("session/ses_demo/prompt", json!({"text":"draft"}));
            let response = send(&transport, path, Some(input)).await;
            assert_eq!(response.status, 409, "{path} {outcome:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
                {
                    let reason = match outcome {
                        SessionCommandOutcome::Refused {
                            reason: CommandRefusalCause::NotAdmitted,
                        } => "This Mac didn't admit the session.",
                        SessionCommandOutcome::OnRecord { .. } => "That turn has already ended.",
                        SessionCommandOutcome::Unknown { .. } => {
                            "It may have been sent. Look at the session before you send it again."
                        }
                        _ => "It may have been sent. Look at the session before you send it again.",
                    };
                    json!({"error":reason,"message":reason})
                }
            );
        }
        let target = transport.lock().focused.clone().unwrap();
        transport.interrupt_turn(&target, "turn-a").await;
        assert_eq!(backend.commands.lock().unwrap().len(), 2);
        transport.with_driving_core(|core| {
            assert_eq!(core.commands().len(), 2);
            for command in core.commands().values() {
                assert_eq!(
                    command.lifecycle,
                    agstui_driving_core::CommandLifecycle::Wire(outcome.clone())
                );
                assert_eq!(command.router_reply, router_reply);
            }
        });
    }
}

#[tokio::test]
async fn unsaved_decisions_never_acknowledge_a_form() {
    use agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply;
    for reply in [
        ApprovalDecideReply::AlreadyDecided {
            reason: "answered elsewhere".into(),
        },
        ApprovalDecideReply::Unavailable {
            reason: "offline".into(),
        },
        ApprovalDecideReply::Invalid {
            reason: "invalid answer".into(),
        },
    ] {
        let (transport, backend) = setup_with_backend(Backend {
            decision_reply: Some(reply.clone()),
            ..Default::default()
        });
        open(&transport).await;
        get(&transport, "permission/request").await;
        get(&transport, "form").await;
        let response = send(
            &transport,
            "session/ses_demo/form/frm_demo/reply",
            Some(json!({"answer":{"2":"test"}})),
        )
        .await;
        assert_eq!(response.status, 409, "{reply:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
            json!({"error":"decision not saved"})
        );
        assert_eq!(backend.answers.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn one_decision_keeps_its_operation_id_across_timeout_and_cancellation() {
    use std::time::Duration;
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    get(&transport, "permission/request").await;
    backend.stall.store(true, Ordering::SeqCst);
    let answer = || {
        send(
            &transport,
            "session/ses_demo/form/frm_demo/reply",
            Some(json!({"answer":{"2":"test"}})),
        )
    };
    let mut attempt = Box::pin(answer());
    assert!(futures_util::poll!(&mut attempt).is_pending());
    clock.advance(Duration::from_secs(64));
    assert!(futures_util::poll!(&mut attempt).is_pending());
    clock.advance(Duration::from_secs(1));
    assert_eq!(attempt.await.status, 502);
    let mut retry = Box::pin(answer());
    assert!(futures_util::poll!(&mut retry).is_pending());
    assert_eq!(answer().await.status, 409);
    drop(retry);
    backend.stall.store(false, Ordering::SeqCst);
    assert_eq!(answer().await.status, 204);
    assert_eq!(answer().await.status, 404);
    let attempts = backend.answers.lock().unwrap();
    assert_eq!(attempts.len(), 3);
    assert!(attempts.iter().all(|args| args == &attempts[0]));
}

#[path = "approval_fences_test.rs"]
mod approval_fences;
