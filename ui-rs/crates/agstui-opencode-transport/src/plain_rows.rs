//! The plain line for an item that OpenCode has no part for, and the startup noise left out.
use adapter_api::generated::{
    SessionMessageAssistantContentItem as Part, SessionMessageAssistantText,
};
use agstui_projection::{ProjectedBoundedText, ProjectedItem, UnsupportedRole};

fn startup_notice(text: &str) -> bool {
    let text = text.trim();
    text.is_empty()
        || (text.starts_with('{')
            && text.ends_with('}')
            && [
                "\"availableCommands\"",
                "\"configOptions\"",
                "\"currentModeId\"",
                "\"modes\"",
                "\"commands\"",
            ]
            .iter()
            .any(|key| text.contains(key)))
}

/// A provider's session metadata record. Its title already reaches the session list.
fn session_metadata(role: &UnsupportedRole, source_kind: &str) -> bool {
    source_kind == "sessionInfo"
        && match role {
            UnsupportedRole::Session => true,
            UnsupportedRole::Unknown(kind) => kind.as_str() == "session",
            UnsupportedRole::Assistant => false,
        }
}

pub(crate) fn text_part(text: String) -> Part {
    Part::Text(SessionMessageAssistantText {
        text,
        ..Default::default()
    })
}

/// A message's words, saying so when they were cut.
pub(crate) fn message_words(text: &ProjectedBoundedText) -> String {
    let words = text.text.as_str();
    match text.full_bytes.filter(|_| text.cut) {
        Some(bytes) => format!("{words}\n\n[text cut; {bytes} bytes in full]"),
        None => words.to_owned(),
    }
}

/// The line an item draws outside OpenCode's own parts. `None` when it has nothing to show, or
/// when a part of its own shows it.
pub(crate) fn plain_line(item: &ProjectedItem) -> Option<String> {
    match item {
        ProjectedItem::SessionNotice { text, .. } | ProjectedItem::SettingChange { text, .. } => {
            (!startup_notice(text.as_str())).then(|| text.as_str().to_owned())
        }
        ProjectedItem::OversizedNotice { full_bytes, .. } => {
            Some(format!("Oversized message ({full_bytes} bytes)"))
        }
        ProjectedItem::Unsupported {
            role,
            source_kind,
            text,
            ..
        } => (!session_metadata(role, source_kind.as_str())).then(|| {
            let kind = format!("Unsupported item ({})", source_kind.as_str());
            match text {
                Some(text) => format!("{kind}\n{}", text.as_str()),
                None => kind,
            }
        }),
        ProjectedItem::UserMessage { .. }
        | ProjectedItem::AssistantMessage { .. }
        | ProjectedItem::AssistantThinking { .. }
        | ProjectedItem::ToolCall(_)
        | ProjectedItem::Plan { .. }
        | ProjectedItem::Usage { .. } => None,
    }
}
