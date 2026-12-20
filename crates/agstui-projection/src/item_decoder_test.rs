use super::DecodedItem;
use crate::{
    HistoryScope, MessageIdentity, ProjectedItem, ProjectedToolAction, ProjectedToolState,
    ProjectionLimits, PublishError, UnsupportedRole, fixtures::*,
};
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, MessageGroup, SessionPosition,
};
use serde_json::json;
use switchboard_session_payloads::{PlanEntryPriority, PlanEntryState, UsageAmount};

#[test]
fn projects_user_text_metadata_and_large_body_reference() {
    let raw = item(
        1,
        json!({"kind":"user","body":{"kind":"message","text":{"text":"hi\r","cut":true,"fullBytes":"500"},
        "sender":"a\u{202e}","displayAlias":"b\x1b[31m",
        "bodyRef":{"blobId":"01234567-1234-789a-8abc-0123456789ab","mediaType":"text/plain","name":"x\r","fullBytes":"500","sha256Hex":"a".repeat(64),"partOrder":1}}}),
    );
    let decoded = DecodedItem::decode(&raw).unwrap();
    let ProjectedItem::UserMessage {
        text,
        sender,
        display_alias,
        body_ref,
        ..
    } = decoded.item
    else {
        panic!("missing user")
    };
    assert_eq!(text.text.as_str(), "hi");
    assert!(text.cut);
    assert_eq!(text.full_bytes, Some(500));
    assert_eq!(sender.as_str(), "a");
    assert_eq!(display_alias.unwrap().as_str(), "b");
    let reference = body_ref.unwrap();
    assert_eq!(reference.name, "x");
    assert_eq!(reference.full_bytes.get(), 500);
    assert_eq!(
        reference.blob_id.as_str(),
        "01234567-1234-789a-8abc-0123456789ab"
    );
}

#[test]
fn assistant_group_keeps_first_actual_order_plan_tool_and_usage() {
    let dirty = "yes\x1b[0m";
    let group = MessageGroup {
        items: vec![
            assistant(9, 4, json!({"kind":"thinking","text":bounded(dirty)})),
            assistant(10, 4, json!({"kind":"message","text":bounded(dirty)})),
            tool(11, 4, dirty),
            assistant(
                12,
                4,
                json!({"kind":"plan","entries":[{"text":dirty,"state":"inProgress","priority":"high"}]}),
            ),
            usage(13),
        ],
    };
    let bytes = group.items.iter().map(|i| i.byte_len()).sum::<usize>();
    let projection = loaded(ProjectionLimits::default(), page(9, vec![group]));
    let message = &projection.messages()[0];
    assert_eq!(message.estimated_bytes, bytes);
    assert_eq!(message.position, DecimalPosition(9));
    assert_eq!(message.stable_id, "saved:h:group:g4");
    assert_eq!(
        message.identity,
        MessageIdentity::AssistantGroup {
            scope: HistoryScope::SavedHistory("h".into()),
            group_id: "g4".into()
        }
    );
    let [
        ProjectedItem::AssistantThinking { text: thought, .. },
        ProjectedItem::AssistantMessage { text, .. },
        ProjectedItem::ToolCall(call),
        ProjectedItem::Plan { entries, .. },
        ProjectedItem::Usage { reading, .. },
    ] = message.items.as_slice()
    else {
        panic!("wrong group {message:?}")
    };
    assert_eq!(thought.text.as_str(), "yes");
    assert_eq!(text.text.as_str(), "yes");
    assert_eq!(entries[0].text.as_str(), "yes");
    assert_eq!(entries[0].state, PlanEntryState::InProgress);
    assert_eq!(entries[0].priority, Some(PlanEntryPriority::High));
    assert!(matches!(&reading.amount,UsageAmount::Count{value,..} if value.get()==420));
    assert_eq!(call.omitted_locations, Some(5));
    assert_eq!(call.locations[0].line, Some(3));
    assert_eq!(call.locations[0].path.text.as_str(), "yes");
    assert!(
        matches!(&call.action,ProjectedToolAction::Shell{command,folder:Some(folder)} if command.text.as_str()=="yes" && folder.text.as_str()=="yes")
    );
    assert!(
        matches!(&call.state,ProjectedToolState::Failed{exit_code:Some(7),message:Some(msg),output:Some(out)} if msg.text.as_str()=="yes" && out.text.as_str()=="yes")
    );
}

#[test]
fn session_and_supported_other_variants_preserve_their_roles() {
    let mut input = page(
        1,
        vec![
            single(session(1, json!({"kind":"notice","text":"a\r"}))),
            single(session(
                2,
                json!({"kind":"settingChange","text":"b\u{061c}"}),
            )),
            single(session(
                3,
                json!({"kind":"oversizedNotice","originalKind":"c\0","fullBytes":"9007199254740993"}),
            )),
            single(session(
                4,
                json!({"kind":"other","sourceKind":"d\r","text":"e\r"}),
            )),
            single(assistant(5, 5, json!({"kind":"other","sourceKind":"f\r"}))),
            single(usage(6)),
        ],
    );
    input.as_of = SessionPosition::InMemoryRun {
        router_run_id: "h".into(),
        event: DecimalPosition(8),
    };
    let projection = loaded(ProjectionLimits::default(), input);
    let messages = projection.messages();
    assert_eq!(messages[0].stable_id, "run:h:item:i1");
    assert!(
        matches!(&messages[0].items[0],ProjectedItem::SessionNotice{text,..} if text.as_str()=="a")
    );
    assert!(
        matches!(&messages[1].items[0],ProjectedItem::SettingChange{text,..} if text.as_str()=="b")
    );
    assert!(
        matches!(&messages[2].items[0],ProjectedItem::OversizedNotice{original_kind,full_bytes:9007199254740993,..} if original_kind.as_str()=="c")
    );
    assert!(
        matches!(&messages[3].items[0],ProjectedItem::Unsupported{source_kind,role:UnsupportedRole::Session,text:Some(text),..} if source_kind.as_str()=="d" && text.as_str()=="e")
    );
    assert!(
        matches!(&messages[4].items[0],ProjectedItem::Unsupported{source_kind,role:UnsupportedRole::Assistant,text:None,..} if source_kind.as_str()=="f")
    );
    assert_eq!(messages[5].stable_id, "run:h:item:i6");
}
#[test]
fn future_data_degrades_only_the_unreadable_item() {
    let mut changed: serde_json::Value = serde_json::from_str(user(2, "ok").as_str()).unwrap();
    changed["future"] = json!(true);
    let future = assistant(4, 3, json!({"kind":"future\r"}));
    let group = MessageGroup {
        items: vec![
            assistant(3, 3, json!({"kind":"message","text":bounded("ok")})),
            future,
        ],
    };
    let projection = loaded(
        ProjectionLimits::default(),
        page(
            1,
            vec![
                single(user(1, "ok")),
                single(raw(changed)),
                group,
                single(item(5, json!({"kind":"alien\r"}))),
                single(user(6, "ok")),
            ],
        ),
    );
    let messages = projection.messages();
    for index in [0, 4] {
        assert!(matches!(
            messages[index].items[0],
            ProjectedItem::UserMessage { .. }
        ));
    }
    assert_eq!(messages[1].stable_id, "saved:h:item:i2");
    assert_eq!(messages[2].stable_id, "saved:h:group:g3");
    assert!(matches!(
        messages[2].items[0],
        ProjectedItem::AssistantMessage { .. }
    ));
    for (item, kind, subkind) in [
        (&messages[1].items[0], "user", "message"),
        (&messages[2].items[1], "assistant", "future"),
        (&messages[3].items[0], "alien", "alien"),
    ] {
        assert!(
            matches!(item,ProjectedItem::Unsupported{role:UnsupportedRole::Unknown(role),source_kind,text:None,..} if role.as_str()==kind && source_kind.as_str()==subkind)
        );
    }
}

#[test]
fn structural_and_ordering_errors_are_atomic() {
    let mut projection = loaded(ProjectionLimits::default(), users(10, 11));
    let (ticket, _) = projection.refresh_newest();
    let before = format!("{projection:?}");
    let thought = json!({"kind":"thinking","text":bounded("hi")});
    for groups in [
        vec![single(raw(json!({})))],
        vec![single(item(1, json!({"kind":"assistant"})))],
        vec![single(raw(
            json!({"order":"01","id":"x","body":{"kind":"user"}}),
        ))],
        vec![single(raw(
            json!({"order":"1","id":"","body":{"kind":"user"}}),
        ))],
        vec![single(item(1, json!({})))],
        vec![MessageGroup { items: vec![] }],
        vec![MessageGroup {
            items: vec![
                assistant(2, 1, thought.clone()),
                assistant(1, 1, thought.clone()),
            ],
        }],
        vec![MessageGroup {
            items: vec![assistant(1, 1, thought.clone()), assistant(2, 2, thought)],
        }],
        vec![single(user(2, "a")), single(user(1, "b"))],
        vec![single(user(1, "a")), single(user(1, "b"))],
    ] {
        assert!(matches!(
            projection.publish(ticket.clone(), reply(page(1, groups))),
            Err(PublishError::InvalidPage(_))
        ));
        assert_eq!(format!("{projection:?}"), before);
    }
}
