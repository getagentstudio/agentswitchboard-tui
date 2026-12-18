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

async fn submit(source: &Arc<FixtureSessionSource>, sequence: u8, action: Value) -> Value {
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
