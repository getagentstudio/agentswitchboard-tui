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

fn setup() -> (SwitchboardTransport, Arc<Backend>) {
    setup_with_backend(Backend::default())
}

fn setup_with_backend(backend: Backend) -> (SwitchboardTransport, Arc<Backend>) {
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
async fn send(t: &SwitchboardTransport, path: &str, input: Option<Value>) -> Response {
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
async fn get(t: &SwitchboardTransport, path: &str) -> Value {
    let response = send(t, path, None).await;
    assert_eq!(response.status, 200, "{path}");
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}
async fn event(response: &mut Response, kind: &str) -> Value {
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
async fn open(t: &SwitchboardTransport) {
    assert_eq!(get(t, "session").await["partial"], true);
    assert!(t.open_session("ses_demo").await);
    assert_eq!(get(t, "session/ses_demo").await["data"]["id"], "ses_demo");
    assert_eq!(get(t, "session/ses_demo/message").await["data"], json!([]));
}

#[tokio::test]
async fn repeated_session_read_preserves_accepted_focus_until_detach_or_switch() {
    let (transport, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    let focus_state = || {
        let accepted = transport.with_driving_core(
            |core| matches!(core.focus_result(), Some(Ok(result)) if result.accepted),
        );
        (backend.focus_calls.load(Ordering::SeqCst), accepted)
    };
    get(&transport, "session").await;
    assert!(transport.open_session("ses_demo").await);
    let initial = get(&transport, "session/ses_demo").await;
    assert_eq!(focus_state(), (1, true));

    // Hold a redundant RPC open so a transient loss of focus is observable.
    backend.stall_focus.store(true, Ordering::SeqCst);
    let mut reopen = Box::pin(transport.open_session("ses_demo"));
    assert_eq!(
        futures_util::poll!(&mut reopen),
        std::task::Poll::Ready(true)
    );
    let mut duplicate = Box::pin(get(&transport, "session/ses_demo"));
    let response = futures_util::poll!(&mut duplicate);
    assert_eq!(
        focus_state(),
        (1, true),
        "repeat GET must preserve accepted focus"
    );
    assert_eq!(response, std::task::Poll::Ready(initial.clone()));
    backend.stall_focus.store(false, Ordering::SeqCst);

    transport.detach();
    assert_eq!(get(&transport, "session/ses_demo").await, initial);
    assert_eq!(focus_state(), (1, false));
    assert!(transport.open_session("ses_demo").await);
    assert_eq!(focus_state(), (2, true));
    assert!(transport.open_session("ses_1").await);
    assert_eq!(
        get(&transport, "session/ses_1").await["data"]["id"],
        "ses_1"
    );
    assert_eq!(focus_state(), (3, true));
}

#[tokio::test]
async fn background_session_metadata_preserves_focus_approvals_and_attachment() {
    use agstui_driving_core::ApprovalListState;

    let (transport, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    open(&transport).await;
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    get(&transport, "permission/request").await;
    let (target, approvals) = transport.with_driving_core(|core| {
        let target = core.active_focus().unwrap();
        let approvals = core.approvals(target).unwrap();
        assert_eq!(target.session_id, "ses_demo");
        assert!(
            matches!(&approvals.state, ApprovalListState::Ready { items, .. }
            if items.iter().any(|item| item.request_id() == "per_demo"))
        );
        (target.clone(), approvals.clone())
    });
    let attachment = transport.attached.subscribe();
    assert_eq!(
        attachment.borrow().as_ref().map(|(_, id)| id),
        Some(&target)
    );

    let other = get(&transport, "session/ses_1").await;
    assert_eq!(other["data"]["id"], "ses_1");
    assert_eq!(
        backend.focus_calls.load(Ordering::SeqCst),
        1,
        "metadata GET sent session_focus"
    );
    assert!(
        !attachment.has_changed().unwrap(),
        "metadata GET detached the live session"
    );
    assert_eq!(transport.lock().focused.as_ref(), Some(&target));
    transport.with_driving_core(|core| {
        assert_eq!(core.active_focus(), Some(&target));
        assert!(matches!(core.focus_result(), Some(Ok(result)) if result.accepted));
        assert_eq!(core.approvals(&target), Some(&approvals));
    });

    assert!(transport.open_session("ses_demo").await);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    transport.detach();
    assert!(transport.open_session("ses_demo").await);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 2);
    assert!(transport.open_session("ses_1").await);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 3);
    transport.with_driving_core(|core| {
        assert_eq!(core.active_focus().unwrap().session_id, "ses_1");
        assert!(matches!(core.focus_result(), Some(Ok(result)) if result.accepted));
    });
}

#[tokio::test]
async fn screen_listener_reads_settled_focus_and_approvals_after_unlock() {
    use agstui_driving_core::ApprovalListState;

    let (transport, _) = setup();
    let client = transport.clone();
    get(&client, "session").await;
    let screen = Arc::downgrade(&transport.screen);
    let (send, changes) = std::sync::mpsc::channel();
    transport.set_on_change(Arc::new(move || {
        let screen = screen.upgrade().unwrap();
        let state = screen.try_lock().expect("listener ran with screen locked");
        let target = state.focused.as_ref().unwrap();
        assert_eq!(state.core.active_focus(), Some(target));
        assert!(matches!(state.core.focus_result(), Some(Ok(r)) if r.accepted));
        let approvals = state.core.approvals(target).map(|slot| slot.state.clone());
        send.send((target.session_id.clone(), approvals)).unwrap();
    }));

    assert!(client.open_session("ses_demo").await);
    assert_eq!(
        changes.try_recv().expect("missing focus wake"),
        ("ses_demo".into(), None)
    );
    get(&client, "permission/request").await;
    let (id, approvals) = changes.try_recv().expect("missing approvals wake");
    assert_eq!(id, "ses_demo");
    assert!(
        matches!(approvals, Some(ApprovalListState::Ready { items, .. })
        if items.iter().any(|item| item.request_id() == "per_demo"))
    );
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
    client.agent_list(&Default::default()).await.unwrap();
    client.model_list(&Default::default()).await.unwrap();
    client.command_list(&Default::default()).await.unwrap();
    client.config_get(&Default::default()).await.unwrap();
    client.provider_list(&Default::default()).await.unwrap();
    client.project_list(&Default::default()).await.unwrap();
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
    client
        .experimental_job_list(&Default::default())
        .await
        .unwrap();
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

#[tokio::test]
async fn lagged_listener_keeps_the_same_gateway_observation() {
    use agentstudio_gateway_contract::observation_records::{
        Cursor, OrderedRecord, SessionObservation, TranscriptEvent,
    };
    use futures_util::stream;
    use tokio::sync::mpsc;

    let (updates, receiver) = mpsc::channel(1);
    let observation = stream::unfold(receiver, |mut rx| async move {
        rx.recv().await.map(|item| (Ok(item), rx))
    });
    let (transport, _) = setup_with_backend(Backend {
        extra_sessions: 69,
        observation: std::sync::Mutex::new(Some(observation.boxed())),
        ..Default::default()
    });
    let turn = |sequence| SessionObservation::Live {
        cursor: Cursor { epoch: 9, sequence },
        record: OrderedRecord {
            sequence,
            event: TranscriptEvent::TurnStarted {
                turn_id: format!("turn-{sequence}"),
                input_id: format!("input-{sequence}"),
            },
        },
    };
    open(&transport).await;
    let mut events = send(&transport, "event", None).await;
    event(&mut events, "server.connected").await;
    updates.try_send(turn(1)).unwrap();
    assert_eq!(
        event(&mut events, "switchboard.turn.changed").await["data"]["turnID"],
        "turn-1"
    );

    // Leave the receiver idle through the 70-row refresh and one later event.
    let list = get(&transport, "session").await;
    assert_eq!(list["data"].as_array().unwrap().len(), 70);
    get(&transport, "permission/request").await;
    let lag = event(&mut events, "switchboard.events.lagged").await;
    assert_eq!(lag["data"]["skipped"], 7);
    for index in 7..70 {
        let created = event(&mut events, "session.created").await;
        assert_eq!(created["data"]["sessionID"], format!("ses_{index}"));
    }
    assert_eq!(
        event(&mut events, "permission.asked").await["data"]["id"],
        "per_demo"
    );

    // Only the original observation owns this receiver. A reconnect cannot pass.
    updates.try_send(turn(2)).unwrap();
    assert_eq!(
        event(&mut events, "switchboard.turn.changed").await["data"]["turnID"],
        "turn-2"
    );
    assert!(!updates.is_closed());
    drop(events);
    assert!(updates.is_closed());
}

#[tokio::test]
async fn interrupt_alias_targets_the_observed_turn() {
    let (transport, backend) = setup();
    open(&transport).await;
    let mut events = send(&transport, "event", None).await;
    event(&mut events, "server.connected").await;
    event(&mut events, "switchboard.turn.changed").await;
    let response = send(&transport, "session/ses_demo/interrupt", Some(json!({}))).await;
    assert_eq!(response.status, 200);
    let commands = backend.commands.lock().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].request["action"],
        json!({"kind":"interruptTurn","targetTurnId":"turn-a"})
    );
}

#[tokio::test]
async fn event_updates_and_real_decisions_are_coupled_to_their_outcomes() {
    let (t, backend) = setup();
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    open(&t).await;
    event(&mut events, "session.created").await;
    event(&mut events, "switchboard.turn.changed").await;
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
    assert_eq!(
        get(&t, "permission/request").await["data"][0]["id"],
        "per_demo"
    );
    event(&mut events, "permission.asked").await;
    assert_eq!(get(&t, "form").await["data"][0]["id"], "frm_demo");
    event(&mut events, "form.created").await;
    let permission = "session/ses_demo/permission/per_demo/reply";
    let form = "session/ses_demo/form/frm_demo/reply";
    let once = json!({"decision":"once"});
    assert_eq!(
        send(&t, permission, Some(json!({"decision":"always"})))
            .await
            .status,
        400
    );
    assert!(backend.answers.lock().unwrap().is_empty());
    backend.fail.store(true, Ordering::SeqCst);
    for (path, input) in [
        ("session/ses_demo/prompt", json!({"text":"draft"})),
        ("session/ses_demo/abort", json!({})),
        (permission, once.clone()),
        (form, json!({"answer":{"2":"test"}})),
    ] {
        assert_eq!(send(&t, path, Some(input)).await.status, 502, "{path}");
    }
    assert_eq!(backend.commands.lock().unwrap().len(), 2);
    assert_eq!(t.with_driving_core(|c| c.pending_decisions().len()), 2);
    backend.fail.store(false, Ordering::SeqCst);
    assert_eq!(send(&t, permission, Some(once)).await.status, 204);
    event(&mut events, "permission.replied").await;
    assert_eq!(
        send(&t, form, Some(json!({"answer":{"2":"test"}})))
            .await
            .status,
        204
    );
    event(&mut events, "form.replied").await;
    {
        let answers = backend.answers.lock().unwrap();
        assert_eq!(answers.len(), 4);
        assert_eq!(answers[0], answers[2]);
        assert_eq!(answers[1], answers[3]);
        assert_ne!(answers[0].operation_id, answers[1].operation_id);
    }
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(t)).unwrap();
    let prompt = SessionPromptInput {
        session_id: "ses_demo".into(),
        text: "sent".into(),
        ..Default::default()
    };
    let reply = client.session_prompt(&prompt).await.unwrap();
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
        event(&mut events, "session.created").await;
        event(&mut events, "switchboard.turn.changed").await;
        for (path, input) in [
            ("session/ses_demo/prompt", json!({"text":"draft"})),
            ("session/ses_demo/abort", json!({})),
        ] {
            let response = send(&transport, path, Some(input)).await;
            assert_eq!(response.status, 409, "{path} {outcome:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
                json!({"error":"command not confirmed"})
            );
        }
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
async fn unsaved_decisions_never_acknowledge_a_permission_or_form() {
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
        for (path, input) in [
            (
                "session/ses_demo/permission/per_demo/reply",
                json!({"decision":"once"}),
            ),
            (
                "session/ses_demo/form/frm_demo/reply",
                json!({"answer":{"2":"test"}}),
            ),
        ] {
            let response = send(&transport, path, Some(input)).await;
            assert_eq!(response.status, 409, "{path} {reply:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
                json!({"error":"decision not saved"})
            );
        }
        assert_eq!(backend.answers.lock().unwrap().len(), 2);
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
            "session/ses_demo/permission/per_demo/reply",
            Some(json!({"decision":"once"})),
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
