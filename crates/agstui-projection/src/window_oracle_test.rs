//! Build the expected record independently from its wire representation.
use crate::{ProjectedItem, ProjectedToolAction, ProjectedToolState, UnsupportedRole, fixtures::*};
use agentstudio_gateway_contract::session_read_wire::MessageGroup;
use serde_json::json;

pub(crate) struct Row {
    pub id: String,
    pub order: u64,
    pub group: MessageGroup,
}

pub(crate) fn row(index: usize, flavor: u8, text: &str) -> Row {
    let order = u64::try_from(index).unwrap() * 10 + 10;
    let group = match flavor {
        0 => single(user(order, text)),
        1 => MessageGroup {
            items: vec![
                assistant(order, order, json!({"kind":"message","text":bounded(text)})),
                assistant(
                    order + 1,
                    order,
                    json!({"kind":"thinking","text":bounded(text)}),
                ),
                usage(order + 2),
            ],
        },
        2 => single(tool(order, order, text)),
        3 => single(session(order, json!({"kind":"notice","text":text}))),
        _ => single(item(order, json!({"kind":"future\u{202e}\r"}))),
    };
    let id = if matches!(flavor, 1 | 2) {
        format!("saved:h:group:g{order}")
    } else {
        format!("saved:h:item:i{order}")
    };
    Row { id, order, group }
}

pub(crate) fn check_text(item: &ProjectedItem) {
    match item {
        ProjectedItem::UserMessage {
            text,
            sender,
            display_alias,
            ..
        } => {
            assert_eq!(sender.as_str(), "reader");
            assert!(display_alias.is_none());
            assert_eq!(text.text.as_str(), "safe");
        }
        ProjectedItem::AssistantMessage { text, .. }
        | ProjectedItem::AssistantThinking { text, .. } => assert_eq!(text.text.as_str(), "safe"),
        ProjectedItem::ToolCall(call) => {
            let ProjectedToolAction::Shell {
                command,
                folder: Some(folder),
            } = &call.action
            else {
                panic!("missing shell")
            };
            let ProjectedToolState::Failed {
                output: Some(output),
                message: Some(message),
                ..
            } = &call.state
            else {
                panic!("missing failure")
            };
            for field in [
                command,
                folder,
                output,
                message,
                &call.locations[0].path,
                call.title.as_ref().unwrap(),
                call.source_name.as_ref().unwrap(),
            ] {
                assert_eq!(field.text.as_str(), "safe");
            }
        }
        ProjectedItem::SessionNotice { text, .. } => assert_eq!(text.as_str(), "safe"),
        ProjectedItem::Usage { .. } => {}
        ProjectedItem::Unsupported {
            source_kind,
            role: UnsupportedRole::Unknown(kind),
            text: None,
            ..
        } => {
            assert_eq!(source_kind.as_str(), "future");
            assert_eq!(kind.as_str(), "future");
        }
        _ => panic!("unexpected projection {item:?}"),
    }
}
