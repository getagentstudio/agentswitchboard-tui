use super::{message_row, transcript_rows};
use adapter_api::generated::SessionMessageInfo;
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
use agstui_projection::{
    HistoryScope, MessageIdentity, ProjectedBoundedText, ProjectedItem, ProjectedMessage,
    SanitizedText, SeenSpan, UnsupportedRole,
};
use serde_json::Value;

const OPENED_MS: u64 = 1_798_000_000_000;
const NOV_2023_MS: u64 = 1_700_000_000_001;

fn text(value: &str) -> ProjectedBoundedText {
    ProjectedBoundedText {
        text: SanitizedText::sanitize(value),
        cut: false,
        full_bytes: None,
    }
}

fn message(order: u64, seen: Option<(u64, u64)>, item: ProjectedItem) -> ProjectedMessage {
    let item_id = item.item_id().to_owned();
    ProjectedMessage {
        turn_id: None,
        stable_id: format!("saved:h:item:{item_id}"),
        identity: MessageIdentity::Item {
            scope: HistoryScope::SavedHistory("h".into()),
            item_id,
        },
        position: DecimalPosition(order),
        estimated_bytes: 1,
        seen_at_ms: seen.map(|(earliest, latest)| SeenSpan { earliest, latest }),
        items: vec![item],
    }
}

fn prompt(order: u64, seen: Option<u64>) -> ProjectedMessage {
    let item = ProjectedItem::UserMessage {
        item_id: format!("u{order}"),
        text: text("question"),
        sender: SanitizedText::sanitize("reader"),
        display_alias: None,
        body_ref: None,
    };
    message(order, seen.map(|at| (at, at)), item)
}

fn answer(order: u64, seen: Option<(u64, u64)>) -> ProjectedMessage {
    let item = ProjectedItem::AssistantMessage {
        item_id: format!("a{order}"),
        text: text("reply"),
    };
    message(order, seen, item)
}

fn unsupported(order: u64, role: UnsupportedRole, kind: &str) -> ProjectedMessage {
    let item = ProjectedItem::Unsupported {
        item_id: format!("x{order}"),
        role,
        source_kind: SanitizedText::sanitize(kind),
        text: None,
    };
    message(order, Some((OPENED_MS, OPENED_MS)), item)
}

/// Rows must decode as OpenCode's own message type, oldest first as its store keeps them.
fn decoded(mut rows: Vec<Value>) -> Vec<SessionMessageInfo> {
    rows.reverse();
    rows.into_iter()
        .map(|row| serde_json::from_value(row).unwrap())
        .collect()
}

fn ids(rows: &[Value]) -> Vec<&str> {
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

#[test]
fn an_unreported_saved_time_shows_when_the_attachment_opened() {
    for missing in [None, Some(0), Some(999)] {
        let row = message_row(&prompt(1, missing), OPENED_MS).unwrap();
        assert_eq!(row["time"]["created"], OPENED_MS, "{missing:?}");
    }
    let saved = message_row(&prompt(1, Some(NOV_2023_MS)), OPENED_MS).unwrap();
    assert_eq!(saved["time"]["created"], NOV_2023_MS);
    let reply = message_row(&answer(2, Some((OPENED_MS + 5, OPENED_MS + 9))), OPENED_MS).unwrap();
    assert_eq!(reply["time"]["created"], OPENED_MS + 5);
    assert_eq!(reply["time"]["completed"], OPENED_MS + 9);
    // A clock that itself reads before 2001 keeps every nonzero report.
    let early = message_row(&prompt(1, Some(7)), 3).unwrap();
    assert_eq!(early["time"]["created"], 7);
}

#[test]
fn every_saved_turn_ends_with_a_marker_before_the_next_prompt() {
    let window = [
        prompt(1, Some(NOV_2023_MS)),
        answer(2, Some((NOV_2023_MS + 10, NOV_2023_MS + 20))),
        prompt(3, Some(0)),
        answer(4, Some((OPENED_MS + 3_000, OPENED_MS + 4_000))),
    ];
    let running = transcript_rows(
        &window,
        &crate::answer_labels::AnswerLabels::new("Claude"),
        OPENED_MS,
        false,
        |_, _| true,
    );
    assert_eq!(
        ids(&running),
        [
            "saved:h:item:a4",
            "saved:h:item:u3",
            "saved:h:item:a2:idle",
            "saved:h:item:a2",
            "saved:h:item:u1",
        ]
    );
    let marker = &running[2];
    assert_eq!(marker["type"], "idle");
    assert_eq!(marker["time"]["created"], NOV_2023_MS + 20);
    // The live turn's prompt takes the attachment time, so its answer lasts seconds.
    assert_eq!(running[1]["time"]["created"], OPENED_MS);
    let settled = transcript_rows(
        &window,
        &crate::answer_labels::AnswerLabels::new("Claude"),
        OPENED_MS,
        true,
        |_, _| true,
    );
    assert_eq!(ids(&settled)[0], "saved:h:item:a4:idle");
    let messages = decoded(settled);
    assert!(matches!(messages[2], SessionMessageInfo::Idle(_)));
    assert!(matches!(messages[5], SessionMessageInfo::Idle(_)));
}

#[test]
fn a_marker_reaches_every_page_that_holds_either_side_of_its_turn_end() {
    let window = [
        prompt(1, Some(OPENED_MS)),
        answer(2, Some((OPENED_MS, OPENED_MS))),
        prompt(3, Some(OPENED_MS)),
        answer(4, Some((OPENED_MS, OPENED_MS))),
    ];
    let older = transcript_rows(
        &window,
        &crate::answer_labels::AnswerLabels::new("Claude"),
        OPENED_MS,
        true,
        |_, m| m.position.0 < 3,
    );
    assert_eq!(
        ids(&older),
        ["saved:h:item:a2:idle", "saved:h:item:a2", "saved:h:item:u1"]
    );
    let newer = transcript_rows(
        &window,
        &crate::answer_labels::AnswerLabels::new("Claude"),
        OPENED_MS,
        true,
        |_, m| m.position.0 >= 3,
    );
    assert_eq!(
        ids(&newer),
        [
            "saved:h:item:a4:idle",
            "saved:h:item:a4",
            "saved:h:item:u3",
            "saved:h:item:a2:idle",
        ]
    );
}

#[test]
fn provider_session_metadata_is_hidden_but_other_unknown_items_stay_visible() {
    let session = || UnsupportedRole::Unknown(SanitizedText::sanitize("session"));
    for hidden in [
        unsupported(1, UnsupportedRole::Session, "sessionInfo"),
        unsupported(1, session(), "sessionInfo"),
    ] {
        assert_eq!(message_row(&hidden, OPENED_MS), None);
    }
    for (shown, kind) in [
        (
            unsupported(1, UnsupportedRole::Session, "futureWidget"),
            "futureWidget",
        ),
        (unsupported(1, session(), "futureWidget"), "futureWidget"),
        (
            unsupported(1, UnsupportedRole::Assistant, "sessionInfo"),
            "sessionInfo",
        ),
    ] {
        let row = message_row(&shown, OPENED_MS).unwrap();
        assert_eq!(row["text"], format!("Unsupported item ({kind})"));
    }
}

#[test]
fn tools_follow_only_the_observed_turn_or_items_newer_than_its_start() {
    use agstui_projection::ToolActivity;
    let mut current = answer(7, None);
    current.turn_id = None;
    let mut older = current.clone();
    older.position = DecimalPosition(2);
    let after = Some(DecimalPosition(4));
    assert_eq!(ToolActivity::default().inactive_label(&current), None);
    let running = ToolActivity::Running {
        id: "live".into(),
        after,
    };
    let lost = ToolActivity::Lost {
        id: "live".into(),
        after,
    };
    assert_eq!(running.inactive_label(&current), None);
    assert_eq!(lost.inactive_label(&current), Some("Status unknown"));
    assert_eq!(running.inactive_label(&older), None);
    assert_eq!(lost.inactive_label(&older), Some("Stopped"));
    current.turn_id = Some("old".into());
    assert_eq!(lost.inactive_label(&current), Some("Stopped"));
    current.turn_id = Some("live".into());
    assert_eq!(lost.inactive_label(&current), Some("Status unknown"));
}

#[test]
fn a_blank_answer_has_no_row_but_a_draft_keeps_its_words() {
    let mut row = message(
        1,
        None,
        ProjectedItem::AssistantMessage {
            item_id: "a".into(),
            text: text(""),
        },
    );
    assert!(
        message_row(&row, OPENED_MS).is_none(),
        "blank assistant row"
    );
    row.items.push(ProjectedItem::AssistantThinking {
        item_id: "draft".into(),
        text: text("draft words"),
    });
    let draft = message_row(&row, OPENED_MS).unwrap();
    assert_eq!(draft["content"][0]["type"], "text");
    assert_eq!(draft["content"][0]["text"], "draft words");
}

#[test]
fn live_and_reloaded_answer_report_the_same_start_end_and_model() {
    let (source, _) = crate::opencode_transport::tests::setup();
    let mut frames = source.events.subscribe();
    let mut message = answer(1, Some((NOV_2023_MS, NOV_2023_MS + 30)));
    message.turn_id = Some("turn".into());
    let mut labels = crate::answer_labels::AnswerLabels::new("Claude");
    let caps = crate::session_settings::tests::driver().catalog.unwrap();
    labels.observe_start("turn", Some(&caps));
    source.emit_message_change("ses_demo", &labels, &message, None, false, OPENED_MS);
    let mut reload = labels.message_row(&message, OPENED_MS).unwrap();
    labels.label(&mut reload, &message);
    let mut compared = 0;
    while let Ok(bytes) = frames.try_recv() {
        let raw = std::str::from_utf8(&bytes)
            .unwrap()
            .trim()
            .strip_prefix("data: ")
            .unwrap();
        let frame: Value = serde_json::from_str(raw).unwrap();
        match frame["type"].as_str().unwrap() {
            "session.step.started" => {
                assert_eq!(frame["data"]["started"], reload["time"]["created"]);
                assert_eq!(frame["data"]["model"], reload["model"]);
                compared += 1;
            }
            "session.step.ended" => {
                assert_eq!(frame["created"], reload["time"]["completed"]);
                compared += 1;
            }
            _ => {}
        }
    }
    assert_eq!(compared, 2);
}
