//! An answer's items as OpenCode's own message parts, in place order.
use crate::{
    plain_rows::{message_words, plain_line},
    tool_parts::{CallTime, plan_part, tool_parts},
};
use adapter_api::generated::{
    SessionMessageAssistantContentItem as Part, SessionMessageAssistantReasoning,
    SessionMessageAssistantText,
};
use agstui_projection::ProjectedItem;

pub(crate) fn text_part(text: String) -> Part {
    Part::Text(SessionMessageAssistantText {
        text,
        ..Default::default()
    })
}

fn item_parts(item: &ProjectedItem, time: CallTime) -> Vec<Part> {
    match item {
        ProjectedItem::UserMessage { text, .. } | ProjectedItem::AssistantMessage { text, .. } => {
            vec![text_part(message_words(text))]
        }
        ProjectedItem::AssistantThinking { text, .. } => {
            vec![Part::Reasoning(SessionMessageAssistantReasoning {
                text: message_words(text),
                ..Default::default()
            })]
        }
        ProjectedItem::ToolCall(call) => tool_parts(call, time),
        ProjectedItem::Plan { item_id, entries } => vec![plan_part(item_id, entries, time)],
        ProjectedItem::SessionNotice { .. }
        | ProjectedItem::SettingChange { .. }
        | ProjectedItem::OversizedNotice { .. }
        | ProjectedItem::Unsupported { .. }
        | ProjectedItem::Usage { .. } => plain_line(item).map(text_part).into_iter().collect(),
    }
}

pub(crate) fn assistant_content(items: &[ProjectedItem], time: CallTime) -> Vec<Part> {
    items
        .iter()
        .flat_map(|item| item_parts(item, time))
        .collect()
}

/// Where OpenCode adds live words. It always extends an answer's last part of that type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LivePart {
    /// The text part with this place among the answer's text parts.
    Text {
        ordinal: i64,
    },
    Reasoning {
        ordinal: i64,
    },
}

/// The part that `item_id`'s live words extend. `None` when another part of its type follows it:
/// its words then arrive with the saved item, not in the wrong part.
pub(crate) fn live_part(items: &[ProjectedItem], item_id: &str) -> Option<LivePart> {
    let place = items.iter().position(|item| item.item_id() == item_id)?;
    let reasoning = match items.get(place)? {
        ProjectedItem::AssistantMessage { .. } => false,
        ProjectedItem::AssistantThinking { .. } => true,
        _ => return None,
    };
    let count = |items: &[ProjectedItem]| {
        assistant_content(items, CallTime::default())
            .iter()
            .filter(|part| match part {
                Part::Text(_) => !reasoning,
                Part::Reasoning(_) => reasoning,
                Part::Tool(_) | Part::Unknown(_) => false,
            })
            .fold(0, |count, _| count + 1)
    };
    let ordinal = count(items.get(..place)?);
    if count(items.get(place + 1..)?) > 0 {
        return None;
    }
    Some(if reasoning {
        LivePart::Reasoning { ordinal }
    } else {
        LivePart::Text { ordinal }
    })
}
