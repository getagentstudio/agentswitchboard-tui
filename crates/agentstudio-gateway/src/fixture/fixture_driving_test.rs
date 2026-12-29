use std::sync::Arc;

use agentstudio_gateway_contract::session_contract::InspectArguments;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use crate::session::session_source::{
    DrivingCall, SessionSource, SessionSourceError, SourcePageOutcome, SourcePageRequest,
    SourcePageSelector,
};

use super::fixture_session;

#[tokio::test]
async fn daily_compaction_refuses_a_running_turn_without_publishing_a_notice_then_succeeds_idle() {
    use agentstudio_gateway_contract::observation_records::{TranscriptEvent, TranscriptItemKind};

    let source = Arc::new(FixtureSessionSource::from_records(1, vec![]));
    source.enable_daily_driving();
    submit(
        &source,
        1,
        json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"start"}]}),
    )
    .await;
    let before = source.snapshot().unwrap().1.len();
    let compact = json!({"kind":"compactSession"});

    let refused = submit(&source, 2, compact.clone()).await;
    assert_eq!(refused["kind"], "refused");
    assert_eq!(refused["reason"], "turnRunning");
    let (_, records) = source.snapshot().unwrap();
    assert_eq!(records.len(), before + 1);
    assert!(matches!(
        records[before].event,
        TranscriptEvent::ReceiptStep
    ));

    submit(&source, 3, json!({"kind":"closeSession"})).await;
    let accepted = submit(&source, 4, compact).await;
    assert_eq!(accepted["kind"], "compactionStarted");
    let (_, records) = source.snapshot().unwrap();
    let notices = records
        .iter()
        .filter_map(|record| match &record.event {
            TranscriptEvent::ItemStarted { item } if item.kind == TranscriptItemKind::Notice => {
                item.text.as_deref()
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(notices, ["Session compacted"]);
}

#[tokio::test]
async fn held_side_chat_leaves_main_commands_live_until_a_separate_release_signal() {
    use futures_util::FutureExt;
    let source = Arc::new(FixtureSessionSource::default());
    let mut held = std::pin::pin!(submit(
        &source,
        1,
        json!({"kind":"sideChat","question":"[hold] why?"})
    ));
    assert!(held.as_mut().now_or_never().is_none());
    assert_eq!(
        submit(
            &source,
            2,
            json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"main"}]})
        )
        .await["kind"],
        "received"
    );
    assert!(!source.publish_next_scripted_batch().unwrap());
    source.append_notice("main update".into()).unwrap();
    assert!(held.as_mut().now_or_never().is_none());
    assert!(source.publish_next_scripted_batch().unwrap());
    assert_eq!(held.now_or_never().unwrap()["kind"], "sideChatAnswered");
    assert!(!source.publish_next_scripted_batch().unwrap());
}

#[tokio::test]
async fn only_the_second_daily_session_forks_and_lists_its_child() {
    use crate::fixture::fixture_workspace_ext::FixtureWorkspaceExt;
    let source = Arc::new(FixtureSessionSource::default());
    let workspace = FixtureWorkspaceExt::new(
        source.clone(),
        Arc::new(agentstudio_test_support::ManualLinkClock::new()),
    )
    .unwrap();
    assert_eq!(
        submit(&source, 1, json!({"kind":"forkSession"})).await["reason"],
        "forkUnsupported"
    );
    let second = fixture_session("ses_fixture_second");
    let fork = source
        .drive(DrivingCall::Submit {
            target: second.clone(),
            request: request(2, json!({"kind":"forkSession"})),
        })
        .await
        .unwrap()
        .router_reply
        .unwrap();
    let id = fork["ending"]["child"]["sessionId"].as_str().unwrap();
    assert!(
        workspace
            .list_sessions(None)
            .sessions
            .iter()
            .any(|s| s.session_id == id)
    );
    assert_eq!(
        source
            .drive(DrivingCall::Submit {
                target: second,
                request: request(3, json!({"kind":"forkSession","cutItemId":"x"}))
            })
            .await
            .unwrap()
            .router_reply
            .unwrap()["ending"]["reason"],
        "forkUnsupported"
    );
}

#[tokio::test]
async fn side_chat_continues_once_per_request_and_never_enters_the_transcript() {
    let source = Arc::new(FixtureSessionSource::default());
    let before = source.snapshot().unwrap().1.len();
    let first = submit(&source, 1, json!({"kind":"sideChat","question":"why?"})).await;
    assert_eq!(first["kind"], "sideChatAnswered");
    let id = first["sideChatId"].as_str().unwrap();
    let follow = json!({"kind":"sideChat","question":"again?","sideChatId":id});
    let second = submit(&source, 2, follow.clone()).await;
    assert_eq!(second["sideChatId"], id);
    assert!(second["answerMarkdown"].as_str().unwrap().contains("2"));
    assert_eq!(submit(&source, 2, follow.clone()).await, second);
    let close = submit(&source, 3, json!({"kind":"closeSideChat","sideChatId":id})).await;
    assert_eq!(close["kind"], "sideChatClosed");
    assert_eq!(submit(&source, 4, follow).await["kind"], "refused");
    let records = source.snapshot().unwrap().1;
    assert!(records.iter().skip(before).all(|record| matches!(
        record.event,
        agentstudio_gateway_contract::observation_records::TranscriptEvent::ReceiptStep
    )));
}

#[tokio::test]
async fn only_archive_ends_the_listed_session() {
    use crate::fixture::fixture_workspace_ext::FixtureWorkspaceExt;
    let source = Arc::new(FixtureSessionSource::default());
    let workspace = FixtureWorkspaceExt::new(
        source.clone(),
        Arc::new(agentstudio_test_support::ManualLinkClock::new()),
    )
    .unwrap();
    let compact = submit(&source, 1, json!({"kind":"compactSession"})).await;
    assert_eq!(compact["kind"], "compactionStarted");
    assert!(compact["turnId"].is_string());
    assert_eq!(
        submit(&source, 2, json!({"kind":"closeSession"})).await["kind"],
        "closed"
    );
    assert_ne!(
        workspace.list_sessions(None).sessions[0]
            .session_state
            .as_deref(),
        Some("ended")
    );
    let prompt = json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"back"}]});
    assert_eq!(
        submit(&source, 4, prompt.clone()).await["reason"],
        "sessionClosed"
    );
    assert_eq!(
        submit(&source, 5, json!({"kind":"reopenSession"})).await["kind"],
        "reopened"
    );
    assert_eq!(submit(&source, 6, prompt).await["kind"], "received");
    assert_eq!(
        submit(&source, 3, json!({"kind":"archiveSession"})).await["kind"],
        "archived"
    );
    let rows = workspace.list_sessions(None).sessions;
    assert_eq!(rows[0].session_state.as_deref(), Some("ended"));
    assert_ne!(rows[1].session_state.as_deref(), Some("ended"));
}

fn request(sequence: u8, action: Value) -> Map<String, Value> {
    let mut request = Map::new();
    request.insert(
        "requestId".into(),
        json!(format!("01900000-0000-7000-8000-0000000000{sequence:02x}")),
    );
    request.insert("expiresAtMs".into(), json!(1_765_000_060_000_u64));
    request.insert("action".into(), action);
    request
}

pub(super) async fn submit(
    source: &Arc<FixtureSessionSource>,
    sequence: u8,
    action: Value,
) -> Value {
    let result = source
        .drive(DrivingCall::Submit {
            target: fixture_target(),
            request: request(sequence, action),
        })
        .await
        .unwrap();
    result.router_reply.unwrap()["ending"].clone()
}

fn queue_change(kind: &str, target: &str, version: u32) -> Value {
    json!({ "kind": kind, "targetRequestId": target, "expectedVersion": version })
}

#[tokio::test]
async fn a_queue_change_takes_its_entry_only_at_the_entrys_version_and_once() {
    // Arrange
    let source = Arc::new(FixtureSessionSource::default());
    let queued = submit(
        &source,
        1,
        json!({ "kind": "queuePrompt", "parts": [{ "kind": "text", "text": "later" }], "settings": {} }),
    )
    .await;
    let target = "01900000-0000-7000-8000-000000000001";

    // Act
    let wrong_version = submit(&source, 2, queue_change("sendQueuedNow", target, 2)).await;
    let sent_now = submit(&source, 3, queue_change("sendQueuedNow", target, 1)).await;
    let again = submit(&source, 4, queue_change("deleteQueued", target, 1)).await;

    // Assert
    assert_eq!(
        (queued["kind"].as_str(), queued["version"].as_u64()),
        (Some("queued"), Some(1))
    );
    assert_eq!(
        (
            wrong_version["kind"].as_str(),
            wrong_version["reason"].as_str()
        ),
        (Some("refused"), Some("versionMismatch"))
    );
    assert_eq!(sent_now["change"]["kind"].as_str(), Some("released"));
    assert_eq!(
        (again["kind"].as_str(), again["reason"].as_str()),
        (Some("refused"), Some("unknownEntry"))
    );
}

#[tokio::test]
async fn a_pulled_back_entry_returns_its_text_and_leaves_the_waiting_list() {
    // Arrange
    let source = Arc::new(FixtureSessionSource::default());
    submit(
        &source,
        1,
        json!({ "kind": "queuePrompt", "parts": [{ "kind": "text", "text": "take me back" }], "settings": {} }),
    )
    .await;
    let target = "01900000-0000-7000-8000-000000000001";

    // Act
    let pulled = submit(&source, 2, queue_change("pullBackQueued", target, 1)).await;
    let after = submit(&source, 3, queue_change("sendQueuedNow", target, 1)).await;

    // Assert
    assert_eq!(pulled["change"]["kind"].as_str(), Some("pulledBack"));
    assert_eq!(
        pulled["change"]["parts"][0]["text"].as_str(),
        Some("take me back")
    );
    assert_eq!(after["reason"].as_str(), Some("unknownEntry"));
}

#[tokio::test]
async fn a_fork_names_a_new_session_that_reads_under_its_own_id_with_the_parents_history() {
    // Arrange
    let source = Arc::new(FixtureSessionSource::default());

    // Act
    let forked = submit(&source, 1, json!({ "kind": "forkSession" })).await;
    let child_id = forked["child"]["sessionId"].as_str().unwrap().to_owned();
    let child = fixture_session(&child_id);
    let inspected = source
        .inspect(InspectArguments {
            target: child.clone(),
        })
        .await;
    let page = source
        .read_page(
            SourcePageRequest {
                target: child.clone(),
                selector: SourcePageSelector::Newest,
                item_limit: 10,
                max_bytes: 4 * 1024 * 1024,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let unknown = source
        .inspect(InspectArguments {
            target: fixture_session("ses_fixture_fork_999"),
        })
        .await;

    // Assert
    assert_eq!(forked["kind"].as_str(), Some("forked"));
    assert_ne!(child_id, "ses_fixture");
    assert_eq!(inspected.unwrap().target, child);
    let SourcePageOutcome::Page(page) = page else {
        panic!("expected the child's page, got {page:?}");
    };
    assert_eq!(
        page.items.len(),
        3,
        "the parent's two items and its fork notice"
    );
    assert!(matches!(unknown, Err(SessionSourceError::Denied)));
}

#[tokio::test]
async fn mixed_prompt_records_only_display_labels_and_slash_commands_are_notices() {
    use agentstudio_gateway_contract::observation_records::{TranscriptEvent, TranscriptItemKind};
    let source = Arc::new(FixtureSessionSource::from_records(1, vec![]));
    submit(&source,1,json!({"kind":"autoPrompt","parts":[
        {"kind":"text","text":"review"},{"kind":"skill","name":"code-review"},
        {"kind":"fileRef","path":"src/main.rs"},{"kind":"inlineAttachment","name":"image.png","mediaType":"image/png","data":"YQ=="}]})).await;
    submit(
        &source,
        2,
        json!({"kind":"slashCommand","name":"review-diff","text":"now","parts":[]}),
    )
    .await;
    let (_, records) = source.snapshot().unwrap();
    let items: Vec<_> = records
        .iter()
        .map(|record| match &record.event {
            TranscriptEvent::ItemStarted { item } => (item.kind, item.text.as_deref().unwrap()),
            _ => panic!("expected a displayed item"),
        })
        .collect();
    assert_eq!(
        items,
        [
            (
                TranscriptItemKind::UserMessage,
                "review\n[skill:code-review]\n[file:src/main.rs]\n[attachment:image.png]"
            ),
            (TranscriptItemKind::Notice, "fixture /review-diff")
        ]
    );
}

#[tokio::test]
async fn pulling_back_a_mixed_prompt_returns_only_composer_text() {
    let source = Arc::new(FixtureSessionSource::default());
    submit(
        &source,
        1,
        json!({
            "kind": "queuePrompt",
            "parts": [{"kind":"text","text":"check"}, {"kind":"skill","name":"code-review"}]
        }),
    )
    .await;

    let action = queue_change("pullBackQueued", "01900000-0000-7000-8000-000000000001", 1);
    let ending = submit(&source, 2, action).await;

    assert_eq!(
        ending["change"]["parts"],
        json!([{"kind":"text","text":"check"}])
    );
}

#[tokio::test]
async fn live_submitted_user_item_matches_its_saved_page_before_the_running_signal() {
    use agentstudio_gateway_contract::{
        observation_records::{SessionObservation, TranscriptEvent},
        session_contract::ObserveArguments,
    };
    use futures_util::{FutureExt, StreamExt};
    let source = Arc::new(FixtureSessionSource::from_records(1, vec![]));
    source.enable_daily_driving();
    let follow = || {
        source.observe(
            ObserveArguments {
                target: fixture_target(),
                timeout_seconds: 5,
                max_events: 20,
                max_bytes: 2048,
                after_sequence: None,
                epoch: None,
            },
            CancellationToken::new(),
        )
    };
    let mut stream = follow().await.unwrap();
    assert!(matches!(
        stream.next().await,
        Some(SessionObservation::History {
            record: agentstudio_gateway_contract::observation_records::OrderedRecord {
                event: TranscriptEvent::TurnBaseline { open_turn_id: None },
                ..
            },
            ..
        })
    ));
    assert!(matches!(
        stream.next().await,
        Some(SessionObservation::SnapshotEnd(_))
    ));
    submit(
        &source,
        1,
        json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"saved question"}]}),
    )
    .await;
    let Some(Some(SessionObservation::Live { record, .. })) = stream.next().now_or_never() else {
        panic!("no live record")
    };
    let TranscriptEvent::SessionItem { item } = record.event else {
        panic!("prompt was not published as a session item")
    };
    let (_, history) = source.snapshot().unwrap();
    let saved = super::super::items_as_of(&history, record.sequence);
    assert_eq!(item.as_str(), saved[0].item.as_str());
    assert!(item.as_str().contains("saved question"));
    let Some(Some(SessionObservation::Live { record, .. })) = stream.next().now_or_never() else {
        panic!("missing running signal")
    };
    assert!(matches!(record.event, TranscriptEvent::TurnActivity { .. }));
    submit(&source, 2, json!({"kind":"closeSession"})).await;
    while matches!(stream.next().await, Some(SessionObservation::Live { .. })) {}
    assert!(follow().await.is_err());
    assert_eq!(
        submit(&source, 4, json!({"kind":"reopenSession"})).await["kind"],
        "reopened"
    );
    let mut stream = follow().await.unwrap();
    while matches!(
        stream.next().await,
        Some(SessionObservation::History { .. })
    ) {}
    submit(&source, 3, json!({"kind":"compactSession"})).await;
    let mut notices = Vec::new();
    while let Some(Some(SessionObservation::Live { record, .. })) = stream.next().now_or_never() {
        if let TranscriptEvent::SessionItem { item } = record.event {
            notices.push(
                serde_json::from_str::<Value>(item.as_str()).unwrap()["body"]["body"]["text"]
                    .clone(),
            );
        }
    }
    assert_eq!(notices, [json!("Session compacted")]);
}

#[tokio::test]
async fn lost_file_finalize_can_be_recovered_and_taken_back_without_the_body() {
    use crate::fixture::{
        fixture_script::ClientScenario, fixture_workspace_ext::FixtureWorkspaceExt,
    };
    use crate::session::session_workspace_ext::SessionWorkspaceExtSource;
    use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
    let source = FixtureSessionSource {
        client_scenario: ClientScenario::LostFinalize,
        ..Default::default()
    };
    let source = Arc::new(source);
    let workspace = FixtureWorkspaceExt::new(
        source.clone(),
        Arc::new(crate::clock_tracker::TrackedClock::default()),
    )
    .unwrap();
    let target = fixture_target();
    let id = "01900000-0000-7000-8000-000000000099";
    let begin = ClientTool::SessionAttachmentBegin {
        target: target.clone(),
        request_id: id.into(),
        expires_at_ms: u64::MAX - 1,
        encoded_len: 4,
        sha256_hex: crate::session::command_requests::sha256_hex(b"YWJj"),
        name: "a.pdf".into(),
        media_type: "application/pdf".into(),
    };
    let call = |tool| workspace.client_tool(tool, CancellationToken::new());
    let opened = call(begin.clone()).await.unwrap();
    assert_eq!(opened["stageId"], id);
    let appended = call(ClientTool::SessionAttachmentAppend {
        target: target.clone(),
        stage_id: id.into(),
        offset: 0,
        piece: "YWJj".into(),
    })
    .await
    .unwrap();
    assert_eq!(appended["receivedBytes"], 4);
    assert!(
        call(ClientTool::SessionAttachmentFinalize {
            target,
            stage_id: id.into()
        })
        .await
        .is_err()
    );
    assert_eq!(call(begin).await.unwrap()["attachmentId"], id);
    let queued=submit(&source,1,json!({"kind":"queuePrompt","parts":[{"kind":"text","text":"review"},{"kind":"attachment","attachmentId":id}],"settings":{}})).await;
    assert_eq!(queued["kind"], "queued");
    let pulled = submit(
        &source,
        2,
        queue_change("pullBackQueued", "01900000-0000-7000-8000-000000000001", 1),
    )
    .await;
    assert_eq!(
        pulled["change"]["parts"],
        json!([{"kind":"text","text":"review"},{"kind":"attachment","attachmentId":id,"name":"a.pdf","mediaType":"application/pdf","bytes":3}])
    );
}

#[tokio::test]
async fn expired_return_preserves_text_and_marks_only_the_attachment_expired() {
    let source = Arc::new(FixtureSessionSource {
        client_scenario: crate::fixture::fixture_script::ClientScenario::ExpiredReturn,
        ..Default::default()
    });
    let id = "01900000-0000-7000-8000-000000000099";
    source.remember_attachment(id,json!({"kind":"attachment","attachmentId":id,"name":"sample.png","mediaType":"image/png","bytes":3})).unwrap();
    let queued=submit(&source,1,json!({"kind":"queuePrompt","parts":[{"kind":"text","text":"describe"},{"kind":"attachment","attachmentId":id}],"settings":{}})).await;
    assert_eq!(queued["kind"], "queued");
    let pulled = submit(
        &source,
        2,
        queue_change("pullBackQueued", "01900000-0000-7000-8000-000000000001", 1),
    )
    .await;
    let parts = &pulled["change"]["parts"];
    assert_eq!(parts[0], json!({"kind":"text","text":"describe"}));
    assert_eq!(parts[1]["expiresAtMs"], 0);
    assert_eq!(parts[1]["attachmentId"], id);
}

#[tokio::test]
async fn approval_hints_advance_the_receipt_but_do_not_overtake_the_scripted_reply() {
    let source = Arc::new(FixtureSessionSource::from_records(
        1,
        vec![super::super::record(
            520,
            "previous",
            agentstudio_gateway_contract::observation_records::TranscriptItemKind::UserMessage,
            "previous",
        )],
    ));
    for _ in 0..3 {
        source.approvals_changed(&fixture_target()).unwrap();
    }
    let receipt = source
        .drive(DrivingCall::Submit {
            target: fixture_target(),
            request: request(
                1,
                json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"new prompt"}]}),
            ),
        })
        .await
        .unwrap();
    assert!(matches!(
        receipt.outcome,
        agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome::OnRecord {
            receipt: 524
        }
    ));
    let reply = json!({"id":"reply","order":"522","firstSeenAtMs":12,"body":{"kind":"assistant","group":{"id":"g","order":"522"},"body":{"kind":"message","text":{"text":"scripted","cut":false}}}});
    source
        .append_session_item(1, serde_json::value::to_raw_value(&reply).unwrap())
        .unwrap();
    let (cut, history) = source.snapshot().unwrap();
    let page = super::super::items_as_of(&history, cut.sequence);
    assert_eq!(
        page.iter().map(|s| s.view.order).collect::<Vec<_>>(),
        [520, 521, 522]
    );
    assert!(page[1].item.as_str().contains("new prompt"));
    assert!(page[2].item.as_str().contains("scripted"));
}
