use super::{
    Arc, Backend, Ordering, Response, SwitchboardTransport, Value, event, get, json, open, send,
    setup,
};
use crate::SearchJump;
use adapter_api::{
    client::Client,
    generated::{MessageNotFoundError, SessionMessageGetInput, SessionMessageInfo, V2Event},
};
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, EndReason, OrderedRecord, RawRouterItem, SessionObservation, TranscriptEvent,
    },
    session_read_wire::{
        AssembledPage, DecimalPosition, MessageGroup, PageEdge, ReadPageReply, SearchHitRef,
        SessionPosition,
    },
};
use futures_util::{FutureExt, StreamExt, stream};

#[path = "live_transcript_test.rs"]
mod live_transcript;
#[path = "sessions/reconnect_baseline_test.rs"]
mod reconnect_baseline;

const PAGE: &str = "session/ses_demo/message";

async fn first_older_page() -> (SwitchboardTransport, Arc<Backend>, String, String) {
    let (t, backend) = setup();
    backend.newest_order.store(10, Ordering::SeqCst);
    get(&t, "session").await;
    assert!(t.open_session("ses_demo").await);
    let head = get(&t, PAGE).await;
    let next = head["cursor"]["next"].as_str().unwrap();
    let older = get(&t, &format!("{PAGE}?cursor={next}")).await;
    assert_eq!(older["data"][1]["id"], "saved:h:item:m7");
    let previous = older["cursor"]["previous"].as_str().unwrap();
    assert_eq!(previous, format!("latest-{next}"));
    (
        t,
        backend,
        older["cursor"]["next"].as_str().unwrap().into(),
        previous.into(),
    )
}

async fn assert_stale(t: &SwitchboardTransport, cursor: &str) {
    let reply = send(t, &format!("{PAGE}?cursor={cursor}"), None).await;
    assert_eq!(reply.status, 400);
    let message = "The chat changed. Open it again to read these messages.";
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.bytes().await.unwrap()).unwrap(),
        json!({"error":message,"message":message})
    );
}

#[tokio::test]
async fn issued_reverse_cursor_survives_head_refresh_without_gateway_reads() {
    let (t, backend, _, previous) = first_older_page().await;
    for expected_calls in [2, 3] {
        if expected_calls == 3 {
            get(&t, PAGE).await;
        }
        let newer = get(&t, &format!("{PAGE}?cursor={previous}")).await;
        assert_eq!(
            newer,
            json!({
                "data":[], "cursor":{"next":null,"previous":null}, "newerTrimmed":false
            })
        );
        assert_stale(&t, "latest-bogus").await;
        assert_stale(&t, "bogus").await;
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), expected_calls);
    }
}

#[tokio::test]
async fn retained_boundary_excludes_overlap_and_reuses_rows_already_loaded() {
    for (newest, expected) in [
        (10, vec!["saved:h:item:m6", "saved:h:item:m5"]),
        (11, vec!["saved:h:item:m6"]),
    ] {
        let (t, backend, cursor, _) = first_older_page().await;
        backend.newest_order.store(newest, Ordering::SeqCst);
        get(&t, PAGE).await;
        let path = format!("{PAGE}?cursor={cursor}");
        let page = get(&t, &path).await;
        let ids: Vec<_> = page["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected);
        assert_eq!(page["cursor"]["previous"], format!("latest-{cursor}"));
        assert_eq!(page["cursor"]["next"], "1-2-5");
        assert_eq!(get(&t, &path).await, page);
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), 5);
    }
}

#[tokio::test]
async fn attachment_changes_and_search_retire_both_directions() {
    for reset in ["reopen", "around", "through"] {
        let (t, backend, next, previous) = first_older_page().await;
        match reset {
            "reopen" => {
                t.detach();
                assert!(t.open_session("ses_demo").await);
                assert_stale(&t, &next).await;
                assert_stale(&t, &previous).await;
                get(&t, PAGE).await;
            }
            _ => {
                let hit = SearchHitRef {
                    history_id: "h".into(),
                    item_id: "m10".into(),
                    place: DecimalPosition(10),
                    revision: DecimalPosition(1),
                };
                let jump = if reset == "around" {
                    SearchJump::Around(hit)
                } else {
                    SearchJump::NewestThroughHit(hit)
                };
                let target = t.listed("ses_demo").unwrap().0;
                jump.open(&t, &target).await.unwrap();
                get(&t, PAGE).await;
            }
        }
        let calls = backend.page_calls.load(Ordering::SeqCst);
        assert_stale(&t, &next).await;
        assert_stale(&t, &previous).await;
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), calls);
    }
}

#[tokio::test]
async fn retained_cursor_stops_after_eight_reads_or_exhausted_history() {
    let (t, backend, next, _) = first_older_page().await;
    backend.newest_order.store(26, Ordering::SeqCst);
    get(&t, PAGE).await;
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(t.clone())).unwrap();
    let error = client
        .message_list(&adapter_api::generated::MessageListInput {
            session_id: "ses_demo".into(),
            cursor: Some(next),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(error.declared().unwrap().status, 400);
    assert_eq!(
        error.tui_message(),
        "The chat changed while loading earlier messages. Scroll up to try again."
    );
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 11);

    let (t, backend, last, _) = first_older_page().await;
    backend.newest_order.store(0, Ordering::SeqCst);
    get(&t, PAGE).await;
    let reads = backend.page_calls.load(Ordering::SeqCst);
    let end = get(&t, &format!("{PAGE}?cursor={last}")).await;
    assert_eq!(end["data"], json!([]));
    assert_eq!(end["cursor"]["previous"], format!("latest-{last}"));
    assert_eq!(end["cursor"]["next"], Value::Null);
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), reads);
}

#[tokio::test]
async fn only_the_last_sixty_four_edges_in_each_direction_remain_valid() {
    let (t, backend) = setup();
    backend.newest_order.store(150, Ordering::SeqCst);
    get(&t, "session").await;
    assert!(t.open_session("ses_demo").await);
    let mut page = get(&t, PAGE).await;
    let mut older = Vec::new();
    let mut newer = Vec::new();
    for _ in 0..65 {
        let cursor = page["cursor"]["next"].as_str().unwrap().to_owned();
        page = get(&t, &format!("{PAGE}?cursor={cursor}")).await;
        older.push(cursor);
        newer.push(page["cursor"]["previous"].as_str().unwrap().to_owned());
    }
    assert_stale(&t, &older[1]).await;
    assert_stale(&t, &newer[0]).await;
    let reverse = get(&t, &format!("{PAGE}?cursor={}", newer[1])).await;
    assert_eq!(reverse["data"], json!([]));
    let cached = get(&t, &format!("{PAGE}?cursor={}", older[2])).await;
    assert_eq!(cached["data"][0]["id"], "saved:h:item:m144");
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 66);
}

#[tokio::test]
async fn stream_reset_retires_edges_and_revocation_refuses_access() {
    for reason in [EndReason::StartAgain, EndReason::NotAdmitted] {
        let (t, backend, next, previous) = first_older_page().await;
        *backend.observation.lock().unwrap() =
            Some(stream::iter([Ok(SessionObservation::Ended(reason))]).boxed());
        let mut events = send(&t, "event", None).await;
        super::event(&mut events, "server.connected").await;
        super::event(&mut events, "switchboard.observation.ended").await;
        for cursor in [&next, &previous] {
            if reason == EndReason::NotAdmitted {
                let response = send(&t, &format!("{PAGE}?cursor={cursor}"), None).await;
                assert_eq!(response.status, 404);
                let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
                assert_eq!(body["message"], "You can no longer read this chat.");
            } else {
                assert_stale(&t, cursor).await;
            }
        }
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), 2);
    }
}

fn message_item(order: u64, group: Option<u64>, text: &str) -> RawRouterItem {
    let text = json!({"text":text,"cut":false});
    let body = match group {
        Some(group) => json!({
            "kind":"assistant","group":{"id":format!("g{group}"),"order":group.to_string()},
            "body":{"kind":"message","text":text}
        }),
        None => json!({"kind":"user","body":{"kind":"message","sender":"reader","text":text}}),
    };
    serde_json::from_str(
        &json!({
            "id":format!("i{order}"),"order":order.to_string(),"firstSeenAtMs":10,"body":body
        })
        .to_string(),
    )
    .unwrap()
}

fn item_record(sequence: u64, item: RawRouterItem) -> OrderedRecord {
    OrderedRecord {
        sequence,
        event: TranscriptEvent::SessionItem { item },
    }
}

#[tokio::test]
async fn around_hit_resolves_only_items_in_the_target_transcript() {
    let (transport, _) = setup();
    open(&transport).await;
    let target = transport.listed("ses_demo").unwrap().0;
    let hit = SearchHitRef {
        history_id: "h".into(),
        item_id: "i3".into(),
        place: DecimalPosition(3),
        revision: DecimalPosition(1),
    };
    let page = AssembledPage {
        pin_id: "around".into(),
        as_of: SessionPosition::SavedHistory {
            history_id: "h".into(),
            event: DecimalPosition(3),
        },
        older: PageEdge::Exhausted,
        newer: PageEdge::Exhausted,
        hit: None,
        hit_depth: None,
        messages: vec![
            MessageGroup {
                items: vec![message_item(1, None, "question")],
            },
            MessageGroup {
                items: vec![
                    message_item(2, Some(2), "first"),
                    message_item(3, Some(2), "match"),
                ],
            },
        ],
    };
    {
        let mut screen = transport.lock();
        let projection = &mut screen.attachment.as_mut().unwrap().projection;
        let (ticket, _) = projection.request_around(hit);
        projection
            .publish(
                ticket,
                ReadPageReply::Ok {
                    target: target.clone(),
                    page,
                },
            )
            .unwrap();
    }
    let resolve = |id| transport.message_stable_id_for_item(&target, id);
    assert_eq!(resolve("i1").as_deref(), Some("saved:h:item:i1"));
    assert_eq!(resolve("i3").as_deref(), Some("saved:h:group:g2"));
    assert_eq!(resolve("missing"), None);
    let mut other = target;
    other.session_id = "ses_other".into();
    assert_eq!(transport.message_stable_id_for_item(&other, "i1"), None);
}

fn live_item(sequence: u64, item: RawRouterItem) -> SessionObservation {
    SessionObservation::Live {
        cursor: Cursor { epoch: 9, sequence },
        record: item_record(sequence, item),
    }
}

// Seed the projection with a whole page before polling the real event endpoint.
async fn observe_loaded_page(
    items: Vec<RawRouterItem>,
    observations: Vec<SessionObservation>,
) -> (SwitchboardTransport, Response) {
    let (transport, backend) = setup();
    open(&transport).await;
    {
        let mut screen = transport.lock();
        let attachment = screen.attachment.as_mut().unwrap();
        let page = AssembledPage {
            pin_id: "initial".into(),
            as_of: SessionPosition::SavedHistory {
                history_id: "h".into(),
                event: DecimalPosition(60),
            },
            older: PageEdge::Exhausted,
            newer: PageEdge::Exhausted,
            hit: None,
            hit_depth: None,
            messages: items
                .into_iter()
                .map(|item| MessageGroup { items: vec![item] })
                .collect(),
        };
        let (ticket, _) = attachment.projection.refresh_newest();
        attachment
            .projection
            .publish(
                ticket,
                ReadPageReply::Ok {
                    target: attachment.target.clone(),
                    page,
                },
            )
            .unwrap();
    }
    *backend.observation.lock().unwrap() = Some(
        stream::iter(observations.into_iter().map(Ok))
            .chain(stream::pending())
            .boxed(),
    );
    let mut events = send(&transport, "event", None).await;
    event(&mut events, "server.connected").await;
    (transport, events)
}

fn next_frame(events: &mut Response, kind: &str) -> Value {
    event(events, kind)
        .now_or_never()
        .unwrap_or_else(|| panic!("missing {kind}"))
}

fn assert_quiet_at(transport: &SwitchboardTransport, events: &mut Response, sequence: u64) {
    let extra = events.body.next().now_or_never();
    assert!(extra.is_none(), "unexpected SSE frame: {extra:?}");
    assert_eq!(
        transport.with_projection(|p| p.cursor()),
        Some(Some(Cursor { epoch: 9, sequence }))
    );
}

#[tokio::test]
async fn saved_assistant_row_is_settled_for_opencode() {
    let (transport, _) = observe_loaded_page(vec![message_item(1, Some(1), "saved")], vec![]).await;
    let row = transport
        .with_projection(|p| crate::transcript_rows::message_row(&p.messages()[0], 0))
        .flatten()
        .unwrap();
    // The saved item's own first-seen time, on a test clock that reads before 2001.
    assert_eq!(row["time"], json!({"created":10, "completed":10}));
    let SessionMessageInfo::Assistant(assistant) = serde_json::from_value(row).unwrap() else {
        panic!("expected assistant row");
    };
    assert_eq!(assistant.time.completed, Some(10.0));
}

#[tokio::test]
async fn message_get_reads_the_focused_row_and_declares_missing_messages() {
    let (transport, _) = observe_loaded_page(
        vec![
            message_item(1, None, "question"),
            message_item(2, Some(1), "saved"),
        ],
        vec![],
    )
    .await;
    let row = get(&transport, &format!("{PAGE}/saved%3Ah%3Agroup%3Ag1")).await;
    assert_eq!(row["data"]["id"], "saved:h:group:g1");
    assert_eq!(row["data"]["content"][0]["text"], "saved");
    let client =
        Client::with_transport("http://switchboard.invalid", Arc::new(transport.clone())).unwrap();
    let lookup = |id: &str| SessionMessageGetInput {
        session_id: "ses_demo".into(),
        message_id: id.into(),
    };
    let answer = client
        .session_message_get(&lookup("saved:h:group:g1"))
        .await
        .unwrap();
    assert!(matches!(answer, SessionMessageInfo::Assistant(_)));
    let question = client
        .session_message_get(&lookup("saved:h:item:i1"))
        .await
        .unwrap();
    assert!(matches!(question, SessionMessageInfo::User(_)));
    let missing = "saved:h:group:missing+%3A/é";
    let error = client
        .session_message_get(&lookup(missing))
        .await
        .unwrap_err();
    let declared = error.declared().unwrap();
    assert_eq!(declared.status, 404);
    let detail = declared.decode::<MessageNotFoundError>().unwrap();
    assert_eq!(detail.tag, "MessageNotFoundError");
    assert_eq!(detail.session_id, "ses_demo");
    assert_eq!(detail.message_id, missing);
    assert_eq!(detail.message, "message not found");
    for invalid in ["bad%", "bad%XZ", "bad%FF"] {
        assert_eq!(
            send(&transport, &format!("{PAGE}/{invalid}"), None)
                .await
                .status,
            400
        );
    }
    let other = send(&transport, "session/other/message/saved:h:item:i1", None).await;
    assert_eq!(other.status, 409);
    transport.detach();
    assert!(transport.open_session("ses_demo").await);
    assert_eq!(
        send(&transport, &format!("{PAGE}/saved:h:item:i1"), None)
            .await
            .status,
        403
    );
}

#[tokio::test]
async fn message_get_refuses_a_revoked_attachment() {
    let (transport, mut events) = observe_loaded_page(
        vec![message_item(1, None, "private")],
        vec![SessionObservation::Ended(EndReason::NotAdmitted)],
    )
    .await;
    next_frame(&mut events, "switchboard.observation.ended");
    let response = send(&transport, &format!("{PAGE}/saved:h:item:i1"), None).await;
    assert_eq!(response.status, 403);
}

#[tokio::test]
async fn snapshot_replay_of_sixty_loaded_rows_is_silent_and_preserves_order() {
    let items: Vec<_> = (1..=60)
        .map(|n| message_item(n, (n % 2 == 0).then_some(n), "loaded"))
        .collect();
    let history = (1..=60)
        .zip(items.iter().cloned())
        .map(|(sequence, item)| SessionObservation::History {
            cursor: Cursor { epoch: 9, sequence },
            record: item_record(sequence, item),
        })
        .collect();
    let (transport, mut events) = observe_loaded_page(items, history).await;
    assert_quiet_at(&transport, &mut events, 60);
    transport
        .with_projection(|p| {
            assert_eq!(p.messages().len(), 60);
            for (n, row) in (1..=60).zip(p.messages()) {
                let id = if n % 2 == 0 {
                    format!("saved:h:group:g{n}")
                } else {
                    format!("saved:h:item:i{n}")
                };
                assert_eq!(row.stable_id, id);
            }
        })
        .unwrap();
}

#[tokio::test]
async fn loaded_prompt_revision_never_redelivers_the_inbox_item() {
    let revision = message_item(1, None, "edited");
    let (transport, mut events) = observe_loaded_page(
        vec![
            message_item(1, None, "original"),
            message_item(2, Some(2), "answer"),
        ],
        vec![live_item(61, revision.clone()), live_item(62, revision)],
    )
    .await;
    let update = next_frame(&mut events, "switchboard.transcript.updated");
    assert_eq!(update["data"]["sessionID"], "ses_demo");
    assert_eq!(update["data"]["message"]["id"], "saved:h:item:i1");
    assert_eq!(update["data"]["message"]["text"], "edited");
    assert_quiet_at(&transport, &mut events, 62);
}

fn assert_completed_text(events: &mut Response, id: &str, place: usize, text: &str) {
    let start = next_frame(events, "session.text.started");
    let end = next_frame(events, "session.text.ended");
    let step = next_frame(events, "session.step.ended");
    for frame in [&start, &end, &step] {
        assert_eq!(frame["durable"]["aggregateID"], "ses_demo");
        assert_eq!(frame["data"]["sessionID"], "ses_demo");
        assert_eq!(frame["data"]["assistantMessageID"], id);
    }
    assert_eq!(start["data"]["ordinal"], place);
    assert_eq!(end["data"]["ordinal"], place);
    assert_eq!(end["data"]["text"], text);
    assert_eq!(step["data"]["finish"], "stop");
}

#[tokio::test]
async fn live_assistant_text_and_completion_decode_as_opencode_store_events() {
    let text = "Live answer\nwith a second line";
    let (transport, mut events) =
        observe_loaded_page(vec![], vec![live_item(61, message_item(1, Some(1), text))]).await;
    let mut decode =
        |kind: &str| serde_json::from_value::<V2Event>(next_frame(&mut events, kind)).unwrap();
    assert!(matches!(
        decode("session.step.started"),
        V2Event::SessionStepStarted(_)
    ));
    assert!(matches!(
        decode("session.text.started"),
        V2Event::SessionTextStarted(_)
    ));
    let V2Event::SessionTextEnded(ended) = decode("session.text.ended") else {
        panic!("missing assistant text");
    };
    assert_eq!(ended.data.text, text);
    assert_eq!(ended.data.assistant_message_id.as_str(), "saved:h:group:g1");
    assert!(matches!(
        decode("session.step.ended"),
        V2Event::SessionStepEnded(_)
    ));
    next_frame(&mut events, "session.message.content.updated");
    assert_quiet_at(&transport, &mut events, 61);
}

#[tokio::test]
async fn assistant_revision_and_group_extension_only_update_visible_content() {
    let usage = serde_json::from_str(
        &json!({
            "id":"i4","order":"4","firstSeenAtMs":10,"body":{"kind":"session",
            "body":{"kind":"usage","reading":{"metric":{"kind":"inputTokens"},
            "amount":{"kind":"count","value":"42"},"scope":"turn"}}}
        })
        .to_string(),
    )
    .unwrap();
    let (transport, mut events) = observe_loaded_page(
        vec![message_item(2, Some(2), "first")],
        vec![
            live_item(61, message_item(2, Some(2), "changed")),
            live_item(62, message_item(3, Some(2), "more")),
            live_item(63, usage),
        ],
    )
    .await;
    for (place, text) in [(0, "changed"), (1, "more")] {
        assert_completed_text(&mut events, "saved:h:group:g2", place, text);
        let update = next_frame(&mut events, "session.message.content.updated");
        assert_eq!(update["data"]["messageID"], "saved:h:group:g2");
        assert_eq!(update["data"]["content"][0]["text"], "changed");
        assert_eq!(update["data"]["content"][place]["text"], text);
    }
    assert_quiet_at(&transport, &mut events, 63);
    assert_eq!(
        transport.with_projection(|p| p.messages()[0].items.len()),
        Some(3)
    );
}

#[tokio::test]
async fn new_live_prompt_and_answer_still_publish_both_event_pairs() {
    let (transport, mut events) = observe_loaded_page(
        vec![],
        vec![
            live_item(61, message_item(1, None, "new question")),
            live_item(62, message_item(2, Some(2), "new answer")),
        ],
    )
    .await;
    let prompt = next_frame(&mut events, "session.inbox.enqueued");
    assert_eq!(prompt["data"]["item"]["payload"]["text"], "new question");
    let delivered = next_frame(&mut events, "session.inbox.delivered");
    assert_eq!(delivered["data"]["inboxID"], "saved:h:item:i1");
    let started = next_frame(&mut events, "session.step.started");
    assert_eq!(started["data"]["assistantMessageID"], "saved:h:group:g2");
    assert_completed_text(&mut events, "saved:h:group:g2", 0, "new answer");
    let updated = next_frame(&mut events, "session.message.content.updated");
    assert_eq!(updated["data"]["content"][0]["text"], "new answer");
    assert_quiet_at(&transport, &mut events, 62);
}
