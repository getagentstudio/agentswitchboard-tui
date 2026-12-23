use super::*;
use agstui_driving_core::BackendError;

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
        assert!(
            row["description"]
                .as_str()
                .unwrap()
                .contains("Codex native sessions")
        );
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
        HistoryScope, MessageIdentity, ProjectedItem, ProjectedMessage, ProjectedPlanEntry,
        SanitizedText,
    };
    let row = |item| {
        crate::transcript_rows::message_row(
            &ProjectedMessage {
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
        (
            ProjectedItem::Plan {
                item_id: "i".into(),
                entries: vec![ProjectedPlanEntry {
                    text: SanitizedText::sanitize("Read logs"),
                    state: serde_json::from_value(json!("inProgress")).unwrap(),
                    priority: None,
                }],
            },
            "Read logs",
        ),
    ] {
        let row = row(item).unwrap();
        assert_eq!(row["type"], "system");
        assert_eq!(row["description"], summary);
        assert!(row["text"].as_str().unwrap().contains(summary));
    }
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
