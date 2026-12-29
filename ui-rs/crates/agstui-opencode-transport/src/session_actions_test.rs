use super::*;
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, OrderedRecord, QueuePauseReason, SessionObservation, TranscriptEvent, TurnActivity,
    },
    session_command_wire::SessionCommandOutcome,
};

#[tokio::test]
async fn uncertain_prompt_repeated_enter_keeps_one_operation_until_refusal() {
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandResult, SessionCommandStatusArguments,
    };
    let (transport, backend) = setup_with_backend(Backend {
        command_reply: Some((SessionCommandOutcome::CannotTellYet, None)),
        ..Default::default()
    });
    open(&transport).await;
    for id in ["msg_first", "msg_next"] {
        let response = send(
            &transport,
            "session/ses_demo/prompt",
            Some(json!({"text":"same draft","id":id})),
        )
        .await;
        assert_eq!(response.status, 409);
        assert_eq!(
            backend.commands.lock().unwrap().len(),
            1,
            "no second submission while delivery is unknown"
        );
    }
    let first = backend.commands.lock().unwrap()[0].clone();
    let command_id = first.request["requestId"].as_str().unwrap().to_owned();
    *backend.status_reply.lock().unwrap() = Some(SessionCommandResult {
        command_id: command_id.clone(),
        outcome: SessionCommandOutcome::NotAdmitted,
        returned_text: None,
        router_reply: None,
    });
    transport
        .check_status(SessionCommandStatusArguments {
            command_id,
            target: first.target,
        })
        .await;
    assert_eq!(
        transport.take_undelivered("ses_demo").unwrap().0,
        "same draft"
    );
    assert!(transport.take_undelivered("ses_demo").is_none());
    assert_eq!(
        send(
            &transport,
            "session/ses_demo/prompt",
            Some(json!({"text":"same draft"}))
        )
        .await
        .status,
        409
    );
    assert_eq!(backend.commands.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn archive_and_another_session_cannot_consume_a_return() {
    let (t, _) = setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    t.offer_return(&target, "return-1", "private".into());
    let item = t.waiting_writing(Some("ses_demo")).unwrap();
    let previous = t.lock().chats.get(&target).cloned().unwrap_or_default();
    assert!(
        t.lock()
            .change_availability(&target, agstui_projection::AvailabilityEvent::Archived)
    );
    assert!(t.waiting_writing(Some("ses_demo")).is_none());
    assert!(!t.confirm_writing(&item, "private"));
    assert!(t.open_session("ses_1").await);
    assert!(t.waiting_writing(Some("ses_1")).is_none());
    assert!(!t.confirm_writing(&item, "private"));
    // Archive is terminal. Simulate a new accessible projection of the same chat.
    t.lock().chats.insert(target.clone(), previous);
    assert!(t.open_session("ses_demo").await);
    get(&t, "session/ses_demo/message").await;
    let same = t.waiting_writing(Some("ses_demo")).unwrap();
    assert_eq!(item.revision, same.revision);
    assert!(t.confirm_writing(&same, "private"));
    assert!(t.waiting_writing(Some("ses_demo")).is_none());
}

#[path = "fork_errors_test.rs"]
mod fork_errors;

#[tokio::test]
async fn only_named_interrupts_can_stop_the_observed_turn() {
    let (transport, backend) = setup();
    open(&transport).await;
    let mut events = send(&transport, "event", None).await;
    event(&mut events, "server.connected").await;
    event(&mut events, "switchboard.turn.changed").await;
    for verb in ["interrupt", "abort"] {
        let response = send(
            &transport,
            &format!("session/ses_demo/{verb}"),
            Some(json!({"take_back":true})),
        )
        .await;
        assert_eq!(response.status, 409);
    }
    let target = transport.lock().focused.clone().unwrap();
    transport.interrupt_turn(&target, "turn-stale").await;
    assert!(backend.commands.lock().unwrap().is_empty());
    transport.interrupt_turn(&target, "turn-a").await;
    let commands = backend.commands.lock().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].request["action"],
        json!({"kind":"interruptTurn","targetTurnId":"turn-a"})
    );
}

async fn action(
    t: &SwitchboardTransport,
    method: &'static str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let response = t
        .send(Request {
            url: Url::parse(&format!(
                "http://switchboard.invalid/api/session/ses_demo{path}"
            ))
            .unwrap(),
            method,
            headers: vec![],
            body: (!body.is_null()).then(|| body.to_string().into()),
        })
        .await
        .unwrap();
    let status = response.status;
    let bytes = response.bytes().await.unwrap();
    (
        status,
        if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}

async fn ready(kind: &'static str, ending: Value) -> (SwitchboardTransport, Arc<Backend>) {
    let (t, b) = setup_with_backend(Backend {
        expected_action: Some(kind),
        extra_sessions: 1,
        command_reply: Some((
            SessionCommandOutcome::OnRecord { receipt: 3 },
            Some(json!({"kind":"answered","ending":ending})),
        )),
        ..Default::default()
    });
    get(&t, "session").await;
    assert!(t.open_session("ses_demo").await);
    get(&t, "session/ses_demo/message").await;
    (t, b)
}
#[tokio::test]
async fn rewind_always_requests_a_refusal_and_never_changes_history() {
    let (t, b) = ready(
        "rewindSession",
        json!({"kind":"refused","reason":"rewindUnsupported"}),
    )
    .await;
    let before = t.with_projection(|p| p.messages().to_vec()).unwrap();
    for (method, path) in [
        ("POST", "/revert/stage"),
        ("DELETE", "/revert"),
        ("POST", "/revert/commit"),
    ] {
        let (status, body) = action(&t, method, path, Value::Null).await;
        assert_eq!(status, 409);
        assert_eq!(body["error"], "Undo isn't available for this agent yet.");
        assert_eq!(
            t.with_projection(|p| p.messages().to_vec()).unwrap(),
            before
        );
    }
    let commands = b.commands.lock().unwrap();
    assert_eq!(commands.len(), 3);
    assert!(
        commands
            .iter()
            .all(|c| c.request["action"] == json!({"kind":"rewindSession"}))
    );
}

#[tokio::test]
async fn rename_and_fork_only_publish_confirmed_results() {
    let (t, b) = ready(
        "renameSession",
        json!({"kind":"renamed","title":"confirmed\u{202e}"}),
    )
    .await;
    assert_eq!(action(&t, "PATCH", "", json!({"title":"  "})).await.0, 400);
    assert!(b.commands.lock().unwrap().is_empty());
    assert_eq!(
        action(&t, "PATCH", "", json!({"title":"request"})).await.0,
        204
    );
    assert_eq!(
        get(&t, "session/ses_demo").await["data"]["title"],
        "confirmed"
    );
    let (t, b) = ready(
        "forkSession",
        json!({"kind":"refused","reason":"forkUnsupported"}),
    )
    .await;
    let (status, reply) = action(&t, "POST", "/fork", json!({"cut_item_id":"user-item"})).await;
    assert_eq!(status, 400);
    assert_eq!(reply["error"], "This agent can't copy a session.");
    assert_eq!(
        b.commands.lock().unwrap()[0].request["action"]["cutItemId"],
        "user-item"
    );
    let (t, _) = ready(
        "forkSession",
        json!({"kind":"forked","child":{"sessionId":"ses_1"}}),
    )
    .await;
    let (status, reply) = action(&t, "POST", "/fork", json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(reply["data"]["id"], "ses_1");
    assert!(t.open_session("ses_1").await);
    assert!(t.with_projection(|_| ()).is_none());
}

#[tokio::test]
async fn native_fork_refusal_displays_the_declared_reason() {
    let (transport, _) = ready(
        "forkSession",
        json!({"kind":"refused","reason":"forkUnsupported"}),
    )
    .await;
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(transport)).unwrap();
    let error = client
        .session_fork(&adapter_api::generated::SessionForkInput {
            session_id: "ses_demo".into(),
            before: None,
        })
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("This agent can't copy a session."),
        "{error}"
    );
    assert_eq!(error.declared().unwrap().status, 400);
}

fn observation(sequence: u64, event: TranscriptEvent) -> SessionObservation {
    SessionObservation::Live {
        cursor: Cursor { epoch: 1, sequence },
        record: OrderedRecord { sequence, event },
    }
}
#[tokio::test]
async fn follow_notices_update_title_and_inbox_without_placing_messages() {
    let (mut t, b) = setup();
    let clock = Arc::new(agentstudio_test_support::ManualLinkClock::new());
    clock.advance(std::time::Duration::from_millis(1_798_000_000_000));
    t.clock = clock;
    open(&t).await;
    let queue=serde_json::from_value(json!({"kind":"queueSnapshot","paused":"restart","entries":[{
        "entryId":"01900000-0000-7000-8000-000000000001","version":7,"order":1,"state":"paused","preview":"hi\u{1b}]52;c;abc\u{7}"
    }]})).unwrap();
    *b.observation.lock().unwrap() = Some(
        futures_util::stream::iter([
            Ok(observation(1, queue)),
            Ok(observation(
                2,
                TranscriptEvent::TitleChanged {
                    title: "new\u{1b}[2J title".into(),
                },
            )),
        ])
        .chain(futures_util::stream::pending())
        .boxed(),
    );
    let mut stream = send(&t, "event", None).await;
    event(&mut stream, "server.connected").await;
    let title = event(&mut stream, "session.renamed").await;
    assert_eq!(title["data"]["title"], "new title");
    assert_eq!(
        get(&t, "session/ses_demo").await["data"]["title"],
        "new title"
    );
    let inbox = get(&t, "session/ses_demo/inbox").await;
    assert_eq!(inbox["data"][0]["preview"], "hi");
    assert_eq!(inbox["data"][0]["version"], 7);
    // A waiting prompt has no Router time; it shows as of when the attachment opened.
    assert_eq!(inbox["data"][0]["time"]["created"], 1_798_000_000_000_u64);
    assert_eq!(inbox["paused"], "restart");
    assert_eq!(t.with_projection(|p| p.messages().len()), Some(0));
}

#[tokio::test]
async fn fresh_cut_after_resync_reopens_follow_and_restores_paused_inbox() {
    use futures_util::{FutureExt, stream};

    let (mut t, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    let snapshot = |turn: &str, version: u64| {
        let queue = serde_json::from_value(json!({
            "kind":"queueSnapshot","paused":"restart","entries":[{
                "entryId":"01900000-0000-7000-8000-000000000001","version":version,
                "order":1,"state":"paused","preview":"draft"
            }]
        }))
        .unwrap();
        stream::iter([
            Ok(observation(1, queue)),
            Ok(observation(
                2,
                TranscriptEvent::TurnActivity {
                    turn_id: turn.into(),
                    activity: TurnActivity::Running,
                },
            )),
        ])
    };
    let (resync, requested) = tokio::sync::oneshot::channel();
    *backend.observation.lock().unwrap() = Some(
        snapshot("first", 7)
            .chain(stream::once(async move {
                requested.await.unwrap();
                Ok(observation(
                    3,
                    TranscriptEvent::ResyncRequired { replay_epoch: 2 },
                ))
            }))
            .chain(stream::pending())
            .boxed(),
    );
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    event(&mut events, "switchboard.turn.changed").await;
    event(&mut events, "session.execution.started").await;
    t.with_projection(|p| {
        assert_eq!(p.running_turn_id(), Some("first"));
        assert_eq!(p.queue_paused(), Some(QueuePauseReason::Restart));
        assert_eq!(p.waiting_prompts().len(), 1);
    })
    .unwrap();

    resync.send(()).unwrap();
    event(&mut events, "switchboard.transcript.stale").await;
    t.with_projection(|p| {
        assert!(p.needs_fresh_cut());
        assert!(p.running_turn_id().is_none());
        assert!(p.waiting_prompts().is_empty());
        assert_eq!(p.queue_paused(), None);
    })
    .unwrap();

    *backend.observation.lock().unwrap() = Some(
        snapshot("second", 8)
            .chain(stream::iter([Ok(SessionObservation::SnapshotEnd(
                Cursor {
                    epoch: 9,
                    sequence: 2,
                },
            ))]))
            .chain(stream::pending())
            .boxed(),
    );
    let changes = Arc::new(AtomicU64::new(0));
    let counter = changes.clone();
    t.set_on_change(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    assert!(!t.connection().live());
    event(&mut events, "switchboard.observation.ended").await;
    let before = backend.page_calls.load(Ordering::SeqCst);
    clock.advance(Duration::from_secs(1));
    while let Some(Some(frame)) = events.body.next().now_or_never() {
        frame.unwrap();
    }
    assert!(t.connection().live());
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), before + 1);
    assert_eq!(t.with_projection(|p| p.needs_fresh_cut()), Some(false));
    assert!(changes.load(Ordering::SeqCst) > 0);
    assert!(backend.observation.lock().unwrap().is_none());
    t.with_projection(|p| {
        assert_eq!(p.running_turn_id(), Some("second"));
        assert_eq!(p.queue_paused(), Some(QueuePauseReason::Restart));
        assert_eq!(p.waiting_prompts().len(), 1);
    })
    .unwrap();
    let inbox = get(&t, "session/ses_demo/inbox").await;
    assert_eq!(inbox["paused"], "restart");
    assert_eq!(inbox["data"][0]["preview"], "draft");
    assert_eq!(inbox["data"][0]["version"], 8);
}

fn project_queue(t: &SwitchboardTransport, id: &str, paused: Option<&str>) {
    let state = if paused.is_some() { "paused" } else { "queued" };
    let queue = serde_json::from_value(json!({
        "kind":"queueSnapshot","paused":paused,"entries":[{
            "entryId":id,"version":7,"order":1,"state":state,"preview":"preview"
        }]
    }))
    .unwrap();
    let mut screen = t.lock();
    let generation = screen.generation;
    screen
        .attachment
        .as_mut()
        .unwrap()
        .projection
        .apply_observation(generation, observation(1, queue))
        .unwrap();
}

#[tokio::test]
async fn resume_accepts_remote_pauses_but_never_bypasses_an_explicit_authority_block() {
    let id = "01900000-0000-7000-8000-000000000001";
    for (paused, allowed) in [
        (None, false),
        (Some("authorityUnavailable"), false),
        (Some("userInterrupt"), true),
        (Some("unspecified"), true),
    ] {
        let (transport, backend) = ready(
            "resumeQueue",
            json!({"kind":"queueChanged","change":{"kind":"resumed"}}),
        )
        .await;
        project_queue(&transport, id, paused);
        let (status, reply) = action(
            &transport,
            "PATCH",
            &format!("/inbox/{id}:7"),
            json!({"action":"resume"}),
        )
        .await;

        let commands = backend.commands.lock().unwrap();
        if allowed {
            assert_eq!(status, 204, "{paused:?}");
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].request["action"], json!({"kind":"resumeQueue"}));
        } else {
            assert_eq!(status, 409, "{paused:?}");
            assert_eq!(reply["error"], "Queue resume unavailable");
            assert!(commands.is_empty());
        }
    }
}

#[tokio::test]
async fn queue_commands_bind_the_selected_version_and_never_edit_a_snapshot_locally() {
    let id = "01900000-0000-7000-8000-000000000001";
    for (command, verb, change) in [
        ("sendQueuedNow", "send_now", "released"),
        ("deleteQueued", "delete", "deleted"),
        ("pullBackQueued", "pull_back", "pulledBack"),
        ("resumeQueue", "resume", "resumed"),
        ("pullBackQueued", "pull_back", "beingDelivered"),
        ("deleteQueued", "delete", "alreadyPlaced"),
    ] {
        let refused = matches!(change, "beingDelivered" | "alreadyPlaced");
        let ending = if refused {
            json!({"kind":change})
        } else {
            json!({"kind":"queueChanged","change":{"kind":change,"parts":[{"kind":"text","text":"full draft"}]}})
        };
        let (t, b) = ready(command, ending).await;
        project_queue(&t, id, Some("restart"));
        let method = if verb == "delete" { "DELETE" } else { "PATCH" };
        let body = if verb == "delete" {
            Value::Null
        } else {
            json!({"action":verb})
        };
        let (status, changed) = action(&t, method, &format!("/inbox/{id}:6"), body.clone()).await;
        assert_eq!(status, 409);
        assert_eq!(
            changed["message"],
            "This prompt changed meanwhile. The list is up to date now."
        );
        assert!(b.commands.lock().unwrap().is_empty());
        let (status, reply) = action(&t, method, &format!("/inbox/{id}:7"), body).await;
        if refused {
            assert_eq!(status, 409);
            assert_eq!(
                reply["error"],
                if change == "beingDelivered" {
                    "This prompt is being sent right now."
                } else {
                    "This prompt was already sent."
                }
            );
            assert!(reply.get("data").is_none());
        } else if verb == "pull_back" {
            assert_eq!(status, 200);
            assert_eq!(reply["data"]["text"], "full draft");
        } else {
            assert_eq!(status, 204)
        }
        let commands = b.commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].request["action"],
            if verb == "resume" {
                json!({"kind":"resumeQueue"})
            } else {
                json!({"kind":command,"targetRequestId":id,"expectedVersion":7})
            }
        );
        assert_eq!(t.with_projection(|p| p.waiting_prompts().len()), Some(1));
    }
}

#[tokio::test]
async fn the_latest_rename_made_here_outlives_provider_title_replays() {
    use futures_util::{FutureExt, stream};
    let (t, backend) = setup_with_backend(Backend {
        expected_action: Some("renameSession"),
        echo_rename: true,
        extra_sessions: 1,
        ..Default::default()
    });
    get(&t, "session").await;
    assert!(t.open_session("ses_demo").await);
    get(&t, "session/ses_demo/message").await;
    for title in ["Alpha", "Beta"] {
        assert_eq!(action(&t, "PATCH", "", json!({"title":title})).await.0, 204);
        assert_eq!(get(&t, "session/ses_demo").await["data"]["title"], title);
    }
    let (feed, replays) = tokio::sync::mpsc::unbounded_channel();
    let replays = stream::unfold(replays, |mut queue| async move {
        queue
            .recv()
            .await
            .map(|observation| (Ok(observation), queue))
    });
    *backend.observation.lock().unwrap() = Some(replays.boxed());
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    let stale = TranscriptEvent::TitleChanged {
        title: "Stale".into(),
    };
    feed.send(observation(1, stale)).unwrap();
    while let Some(Some(frame)) = events.body.next().now_or_never() {
        let text = String::from_utf8(frame.unwrap().to_vec()).unwrap();
        assert!(!text.contains("session.renamed"), "{text}");
    }
    assert_eq!(
        t.with_projection(|p| p.title().map(str::to_owned)),
        Some(Some("Stale".into()))
    );
    assert_eq!(get(&t, "session/ses_demo").await["data"]["title"], "Beta");
    // A list refresh carries the provider's title; only the renamed session keeps its own.
    let list = get(&t, "session").await;
    let titles: Vec<_> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["id"].as_str().unwrap(), row["title"].as_str().unwrap()))
        .collect();
    assert_eq!(titles, [("ses_demo", "Beta"), ("ses_1", "Demo")]);
}

#[path = "daily_actions_test.rs"]
mod daily_actions;
