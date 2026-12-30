use super::*;
use agstui_driving_core::BackendError;

fn apply_ready_frames(data: &opencode_store::Data, events: &mut Response) {
    while let Some(Some(frame)) = events.body.next().now_or_never() {
        let frame = frame.unwrap();
        let text = std::str::from_utf8(&frame)
            .unwrap()
            .strip_prefix("data: ")
            .unwrap();
        data.apply([serde_json::from_str::<V2Event>(text).unwrap()]);
    }
}

#[tokio::test]
async fn native_compact_clears_pending_and_renders_the_live_notice() {
    use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome;
    let scenario = async {
        let (transport, backend) = super::super::setup_with_backend(Backend {
            expected_action: Some("compactSession"),
            command_reply: Some((
                SessionCommandOutcome::OnRecord { receipt: 1 },
                Some(
                    json!({"kind":"answered","ending":{"kind":"compactionStarted","turnId":"turn","eventNumber":1}}),
                ),
            )),
            ..Default::default()
        });
        let transport = Arc::new(transport);
        assert!(transport.refresh_sessions().await);
        let mut bridge = crate::ProjectionStoreBridge::local(transport.clone()).unwrap();
        let id = adapter_api::generated::SessionID::from("ses_demo");
        bridge.open(id.clone()).await.unwrap();
        let item = serde_json::from_str(
            r#"{
            "id":"notice","order":"1","firstSeenAtMs":10,
            "body":{"kind":"session","body":{"kind":"notice","text":"Session compacted"}}
        }"#,
        )
        .unwrap();
        *backend.observation.lock().unwrap() = Some(
            stream::iter([Ok(live_item(1, item))])
                .chain(stream::pending())
                .boxed(),
        );
        let mut events = send(&transport, "event", None).await;
        event(&mut events, "server.connected").await;
        let data = bridge.data();
        let compact = data.compact(&id, None).await.unwrap();
        assert!(
            data.state()
                .pending(&id)
                .iter()
                .any(|item| item.id() == compact.id.as_str())
        );
        apply_ready_frames(data, &mut events);
        data.read(|state| {
            assert!(state.pending(&id).is_empty());
            let [SessionMessageInfo::Synthetic(item)] = state.messages(&id) else {
                panic!("missing compaction notice")
            };
            assert_eq!(item.text, "Session compacted");
        });
    };
    tokio::task::LocalSet::new().run_until(scenario).await;
}

#[tokio::test]
async fn live_user_message_after_around_and_newest_reaches_the_store_once() {
    let scenario = async {
        let (transport, backend) = setup();
        backend.newest_order.store(520, Ordering::SeqCst);
        let transport = Arc::new(transport);
        let mut bridge = crate::ProjectionStoreBridge::local(transport.clone()).unwrap();
        assert!(transport.refresh_sessions().await);
        let id = adapter_api::generated::SessionID::from("ses_demo");
        bridge.open(id.clone()).await.unwrap();
        backend.newest_order.store(120, Ordering::SeqCst);
        bridge
            .jump(SearchJump::Around(SearchHitRef {
                history_id: "h".into(),
                item_id: "m120".into(),
                place: DecimalPosition(120),
                revision: DecimalPosition(1),
            }))
            .await
            .unwrap();
        assert_eq!(transport.with_projection(|p| p.newer_trimmed()), Some(true));
        let data = bridge.data();
        assert!(data.state().message(&id, "saved:h:item:m120").is_some());
        assert!(!data.state().has_newer_messages(&id));
        backend.newest_order.store(520, Ordering::SeqCst);
        data.evict_session(&id);
        data.message_sync(&id).await.unwrap();
        assert!(data.state().message(&id, "saved:h:item:m520").is_some());
        assert!(!data.state().has_newer_messages(&id));
        let live = live_item(521, message_item(521, None, "saved question"));
        *backend.observation.lock().unwrap() =
            Some(stream::iter([Ok(live)]).chain(stream::pending()).boxed());
        let mut events = send(&transport, "event", None).await;
        event(&mut events, "server.connected").await;
        let reply = send(
            &transport,
            "session/ses_demo/prompt",
            Some(json!({"id":"msg_client","text":"saved question"})),
        )
        .await;
        assert_eq!(reply.status, 200);
        apply_ready_frames(data, &mut events);
        data.read(|state| {
            assert!(state.pending(&id).is_empty());
            assert!(state.message(&id, "msg_client").is_none());
            let Some(SessionMessageInfo::User(user)) = state.messages(&id).last() else {
                panic!("missing saved prompt: {:?}", state.messages(&id))
            };
            assert_eq!(user.id.as_str(), "saved:h:item:i521");
            assert_eq!(user.text, "saved question");
            assert_eq!(state.messages(&id).len(), 3);
        });
    };
    tokio::task::LocalSet::new().run_until(scenario).await;
}

fn piece(value: Value) -> SessionObservation {
    SessionObservation::LivePiece {
        frame: serde_json::from_str(&value.to_string()).unwrap(),
    }
}

#[tokio::test]
async fn live_text_starts_only_projected_rows_and_finishes_once() {
    for projected in [true, false] {
        let initial = if projected {
            vec![message_item(3, Some(2), "")]
        } else {
            vec![]
        };
        let (t, mut events) = observe_loaded_page(initial, vec![
            piece(json!({"kind":"openText","ordinal":1,"partRevision":2,"itemId":"i3","partId":"p","text":{"text":"live","cut":false}})),
            piece(json!({"kind":"textAddition","ordinal":2,"partRevision":2,"itemId":"i3","partId":"p","fromByte":4,"text":" text"})),
            live_item(61, message_item(3,Some(2),"live text"))
        ]).await;
        let id = "saved:h:group:g2";
        let started = |events: &mut Response| {
            for kind in ["session.step.started", "session.text.started"] {
                assert_eq!(next_frame(events, kind)["data"]["assistantMessageID"], id);
            }
        };
        if projected {
            started(&mut events);
        }
        for text in ["live", " text"] {
            let delta = next_frame(&mut events, "session.text.delta");
            assert_eq!(delta["data"]["delta"], text);
            assert_eq!(
                delta["data"]["assistantMessageID"],
                if projected { id } else { "i3" }
            );
        }
        if !projected {
            started(&mut events);
        }
        let ended = next_frame(&mut events, "session.text.ended");
        assert_eq!(ended["data"]["text"], "live text");
        assert_eq!(ended["data"]["assistantMessageID"], id);
        assert_eq!(
            next_frame(&mut events, "session.step.ended")["data"]["assistantMessageID"],
            id
        );
        assert_eq!(
            next_frame(&mut events, "session.message.content.updated")["data"]["messageID"],
            id
        );
        assert_quiet_at(&t, &mut events, 61);
    }
}

/// Catches live words added to a part of another item: OpenCode extends the last part of a type.
#[tokio::test]
async fn live_words_extend_only_their_own_part_of_a_longer_answer() {
    let thinking = |text: &str| {
        serde_json::from_value(json!({"id":"t2","order":"2","firstSeenAtMs":10,
            "body":{"kind":"assistant","group":{"id":"g2","order":"2"},
            "body":{"kind":"thinking","text":{"text":text,"cut":false}}}}))
        .unwrap()
    };
    let open = |item: &str| {
        piece(
            json!({"kind":"openText","ordinal":1,"partRevision":2,"itemId":item,"partId":"p",
            "text":{"text":format!("live {item}"),"cut":false}}),
        )
    };
    let (_transport, mut events) = observe_loaded_page(
        vec![thinking("thought")],
        vec![
            live_item(61, message_item(3, Some(2), "first")),
            live_item(62, message_item(4, Some(2), "second")),
            open("t2"),
            open("i3"),
            open("i4"),
        ],
    )
    .await;
    let mut deltas = Vec::new();
    while let Some(Some(frame)) = events.body.next().now_or_never() {
        let frame = frame.unwrap();
        let text = std::str::from_utf8(&frame).unwrap();
        let event: Value = serde_json::from_str(text.strip_prefix("data: ").unwrap()).unwrap();
        if event["type"].as_str().unwrap().ends_with(".delta") {
            deltas.push((
                event["type"].clone(),
                event["data"]["ordinal"].clone(),
                event["data"]["delta"].clone(),
            ));
        }
    }
    // The first text part is not the last one, so its words wait for the saved item.
    let expected = [
        ("session.reasoning.delta", 0, "live t2"),
        ("session.text.delta", 1, "live i4"),
    ];
    assert_eq!(
        deltas,
        expected.map(|(kind, place, words)| (json!(kind), json!(place), json!(words)))
    );
}

#[tokio::test]
async fn only_saved_prompts_are_delivered_after_submission() {
    for (delivery, action) in [("steer", "autoPrompt"), ("queue", "queuePrompt")] {
        let (t, backend) = super::super::setup_with_backend(Backend {
            expected_action: Some(action),
            ..Default::default()
        });
        open(&t).await;
        *backend.observation.lock().unwrap() = Some(
            stream::iter([Ok(live_item(61, message_item(1, None, "question")))])
                .chain(stream::pending())
                .boxed(),
        );
        let mut events = send(&t, "event", None).await;
        event(&mut events, "server.connected").await;
        let reply = send(
            &t,
            "session/ses_demo/prompt",
            Some(json!({"id":"msg_client","text":"question","delivery":delivery})),
        )
        .await;
        assert_eq!(reply.status, 200);
        for (kind, id) in [
            ("session.inbox.enqueued", "msg_client"),
            ("session.inbox.cancelled", "msg_client"),
            ("session.inbox.enqueued", "saved:h:item:i1"),
            ("session.inbox.delivered", "saved:h:item:i1"),
        ] {
            assert_eq!(next_frame(&mut events, kind)["data"]["inboxID"], id);
        }
        assert_quiet_at(&t, &mut events, 61);
    }
}

#[tokio::test]
async fn observation_failure_keeps_sse_alive_until_explicit_reattach() {
    let (t, backend) = setup();
    open(&t).await;
    *backend.observation.lock().unwrap() = Some(
        stream::iter([Err(BackendError::Transport {
            message: "notFound".into(),
        })])
        .boxed(),
    );
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    next_frame(&mut events, "switchboard.observation.ended");
    assert!(events.body.next().now_or_never().is_none());
    assert!(t.with_projection(|p| p.observation_lost()).unwrap());
    t.detach();
    assert!(t.open_session("ses_demo").await);
    get(&t, PAGE).await;
    next_frame(&mut events, "switchboard.turn.changed");
}

#[tokio::test]
async fn initial_page_failure_is_one_readable_notice_until_reconnect() {
    let (t, backend) = setup();
    assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
    backend.page_unavailable.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        let page = get(&t, PAGE).await;
        assert_eq!(page["data"].as_array().unwrap().len(), 1);
        let row = &page["data"][0];
        assert_eq!(row["type"], "system");
        assert_eq!(row["text"], row["description"]);
        assert_eq!(row["description"], crate::READ_FAILED);
    }
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 1);
    backend.page_unavailable.store(false, Ordering::SeqCst);
    t.detach();
    assert!(t.open_session("ses_demo").await);
    assert_eq!(get(&t, PAGE).await["data"], json!([]));
}

#[test]
fn system_rows_hide_only_startup_noise_and_describe_visible_text() {
    use agstui_projection::{
        HistoryScope, MessageIdentity, ProjectedItem, ProjectedMessage, SanitizedText,
    };
    let row = |item| {
        crate::transcript_rows::message_row(
            &ProjectedMessage {
                turn_id: None,
                identity: MessageIdentity::Item {
                    scope: HistoryScope::SavedHistory("h".into()),
                    item_id: "i".into(),
                },
                stable_id: "saved:h:item:i".into(),
                position: DecimalPosition(1),
                estimated_bytes: 1,
                seen_at_ms: None,
                items: vec![item],
            },
            0,
        )
    };
    let notice = |text: &str| ProjectedItem::SessionNotice {
        item_id: "i".into(),
        text: SanitizedText::sanitize(text),
    };
    for key in [
        "availableCommands",
        "configOptions",
        "currentModeId",
        "modes",
        "commands",
    ] {
        let raw = json!({(key):[]}).to_string();
        assert!(row(notice(&raw)).is_none());
        assert!(
            row(ProjectedItem::SettingChange {
                item_id: "i".into(),
                text: SanitizedText::sanitize(&raw)
            })
            .is_none()
        );
    }
    for raw in [
        "default",
        "unknown",
        r#"[{"id":"mode","currentValue":"plan"}]"#,
    ] {
        assert!(
            row(ProjectedItem::SettingChange {
                item_id: "m".into(),
                text: SanitizedText::sanitize(raw)
            })
            .is_none()
        );
    }
    for raw in [r#"[{"id":"mode"}]"#, r#" {"other":true} "#] {
        assert!(row(notice(raw)).is_none());
        assert!(
            row(ProjectedItem::Unsupported {
                item_id: "j".into(),
                role: agstui_projection::UnsupportedRole::Session,
                source_kind: SanitizedText::sanitize("other"),
                text: Some(SanitizedText::sanitize(raw))
            })
            .is_none()
        );
    }
    assert!(row(notice(" \n ")).is_none());
    for (item, summary) in [
        (notice("\n\u{1b}[31mConnected\nmore"), "Connected"),
        (
            ProjectedItem::OversizedNotice {
                item_id: "i".into(),
                original_kind: Default::default(),
                full_bytes: 100,
            },
            "Oversized message (100 bytes)",
        ),
    ] {
        let row = row(item).unwrap();
        assert_eq!(row["type"], "system");
        assert_eq!(row["description"], summary);
        assert!(row["text"].as_str().unwrap().contains(summary));
    }
    assert_eq!(row(notice("[connected]")).unwrap()["text"], "[connected]");
    let long = row(notice(&"é".repeat(250))).unwrap();
    assert_eq!(long["description"].as_str().unwrap().chars().count(), 240);
}

#[test]
fn tab_title_falls_back_to_the_id_tail_after_sanitizing() {
    let title = |id: &str, title: &str| {
        let row = serde_json::from_value(json!({"machineId":"m","sessionId":id,"title":title}));
        crate::opencode_transport::session_info(&row.unwrap(), None)["title"].clone()
    };
    assert_eq!(
        title("abcde123-1000-4000-9000-a123456789ab", " \u{1b}[31m"),
        "456789ab"
    );
    // Same-second UUIDv7s share their first eight characters.
    assert_eq!(
        title("01a2a0dd-1234-7000-8000-1111aaaa2222", ""),
        "aaaa2222"
    );
    assert_eq!(
        title("01a2a0dd-1234-7000-8000-9999bbbb8888", ""),
        "bbbb8888"
    );
    assert_eq!(title(" \u{1b}[0m", ""), "Session");
}

#[tokio::test]
async fn claude_usage_does_not_end_or_duplicate_a_streaming_answer() {
    let usage = serde_json::from_value(json!({
        "id":"context","turn":"turn-a","order":"4","firstSeenAtMs":100,
        "body":{"kind":"session","body":{"kind":"other","sourceKind":"usage","text":r#"{"used":26345,"size":1000000}"#}}
    })).unwrap();
    let (t,mut events)=observe_loaded_page(vec![message_item(3,Some(2),"")], vec![
        piece(json!({"kind":"openText","ordinal":1,"partRevision":2,"itemId":"i3","partId":"p","text":{"text":"live","cut":false}})),
        live_item(61, usage),
        piece(json!({"kind":"textAddition","ordinal":2,"partRevision":2,"itemId":"i3","partId":"p","fromByte":4,"text":" text"})),
        live_item(62, message_item(3,Some(2),"live text")),
    ]).await;
    for kind in [
        "session.step.started",
        "session.text.started",
        "session.text.delta",
        "model.updated",
        "session.text.delta",
        "session.text.ended",
        "session.step.ended",
        "session.message.content.updated",
    ] {
        next_frame(&mut events, kind);
    }
    assert_quiet_at(&t, &mut events, 62);
    assert_eq!(
        t.with_projection(|p| p.context_usage("turn-a").is_some()),
        Some(true)
    );
}

#[tokio::test]
async fn turn_usage_reaches_session_step_saved_answer_and_model_limit() {
    let readings = [
        ("inputTokens", json!({"kind":"count","value":"100"})),
        ("outputTokens", json!({"kind":"count","value":"20"})),
        ("reasoningTokens", json!({"kind":"count","value":"10"})),
        ("cacheReadTokens", json!({"kind":"count","value":"5"})),
        ("cacheWriteTokens", json!({"kind":"count","value":"2"})),
        (
            "contextUsed",
            json!({"kind":"count","value":"137","capacity":"4096"}),
        ),
        (
            "cost",
            json!({"kind":"money","amount":"0.125","currency":"USD"}),
        ),
    ];
    let mut observations = Vec::new();
    for (seq, (metric, amount)) in (1u64..).zip(readings) {
        let item=serde_json::from_value(json!({"id":format!("usage{seq}"),"turn":"measured","order":seq.to_string(),"firstSeenAtMs":10,
            "body":{"kind":"session","body":{"kind":"usage","reading":{"scope":"turn","metric":{"kind":metric},"amount":amount}}}})).unwrap();
        observations.push(live_item(60 + seq, item));
    }
    let assistant=serde_json::from_value(json!({"id":"reply","turn":"measured","order":"8","firstSeenAtMs":11,
        "body":{"kind":"assistant","group":{"id":"answer","order":"8"},"body":{"kind":"message","text":{"text":"done","cut":false}}}})).unwrap();
    observations.push(live_item(68, assistant));
    let (transport, mut events) = observe_loaded_page(vec![], observations).await;
    next_frame(&mut events, "model.updated");
    for tag in [
        "session.step.started",
        "session.text.started",
        "session.text.ended",
    ] {
        next_frame(&mut events, tag);
    }
    let step = next_frame(&mut events, "session.step.ended");
    let info = get(&transport, "session/ses_demo").await;
    let row = get(&transport, &format!("{PAGE}/saved%3Ah%3Agroup%3Aanswer")).await;
    for value in [&step["data"], &info["data"], &row["data"]] {
        assert_eq!(
            value["tokens"],
            json!({"input":100,"output":20,"reasoning":10,"cache":{"read":5,"write":2}}),
            "{value}"
        );
        assert_eq!(value["cost"], 0.125);
    }
    let catalog = get(&transport, "model").await;
    assert!(
        catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == row["data"]["model"]["id"] && m["limit"]["context"] == 4096),
        "{catalog}"
    );
}

#[tokio::test]
async fn unreported_assistant_usage_is_absent() {
    let (t, _) = observe_loaded_page(vec![message_item(1, Some(1), "unmetered")], vec![]).await;
    let row = get(&t, &format!("{PAGE}/saved%3Ah%3Agroup%3Ag1")).await;
    assert!(row["data"].get("tokens").is_none() && row["data"].get("cost").is_none());
    assert_eq!(row["data"]["type"], "assistant");
}

#[tokio::test]
async fn newest_large_answer_renders_all_parts_then_a_hard_refusal_keeps_the_previous_cut() {
    let (transport, backend) = super::super::setup_with_backend(Backend {
        large_assistant: true,
        ..Default::default()
    });
    assert!(transport.refresh_sessions().await);
    assert!(transport.open_session("ses_demo").await);
    let content = |page: &Value| {
        let rows = page["data"].as_array().unwrap();
        let answer = rows.iter().find(|row| row["type"] == "assistant").unwrap();
        let parts = answer["content"].as_array().unwrap();
        assert_eq!(parts.len(), 30);
        for part in parts {
            assert_eq!(part["text"].as_str().unwrap(), "x".repeat(30 * 1024));
        }
    };
    let first = get(&transport, PAGE).await;
    content(&first);
    backend.oversized_newest.store(true, Ordering::SeqCst);
    let refused = get(&transport, PAGE).await;
    assert_eq!(
        refused["data"][0]["text"],
        "The newest message is too large to show here."
    );
    content(&refused);
}

#[tokio::test]
async fn native_newer_cursor_at_a_search_cut_reattaches_to_the_latest_page() {
    let scenario = async {
        let (transport, backend) = setup();
        backend.newest_order.store(520, Ordering::SeqCst);
        let transport = Arc::new(transport);
        let mut bridge = crate::ProjectionStoreBridge::local(transport.clone()).unwrap();
        assert!(transport.refresh_sessions().await);
        let id = adapter_api::generated::SessionID::from("ses_demo");
        bridge.open(id.clone()).await.unwrap();
        let target = transport.lock().focused.clone().unwrap();
        backend.newest_order.store(120, Ordering::SeqCst);
        SearchJump::Around(SearchHitRef {
            history_id: "h".into(),
            item_id: "m120".into(),
            place: DecimalPosition(120),
            revision: DecimalPosition(1),
        })
        .open(&transport, &target)
        .await
        .unwrap();
        let data = bridge.data();
        let window = transport.search_window_for_item(&target, "m120").unwrap();
        assert!(data.message_window(&id, window, None).await.unwrap());
        assert!(data.state().has_newer_messages(&id));
        backend.newest_order.store(520, Ordering::SeqCst);
        assert!(
            data.message_window(&id, opencode_store::Window::Newer, None)
                .await
                .unwrap()
        );
        data.message_sync(&id).await.unwrap();
        assert!(!data.state().has_newer_messages(&id));
        assert!(data.state().message(&id, "saved:h:item:m520").is_some());
    };
    tokio::task::LocalSet::new().run_until(scenario).await;
}

#[path = "session_usage_test.rs"]
mod session_usage;

#[tokio::test]
async fn session_context_and_cost_reach_answer_step_and_model_with_or_without_turn() {
    for turn in [Some("measured"), None] {
        for late in [false, true] {
            session_usage::check_provider_report(turn, late).await;
        }
    }
}
