use crate::ActiveSession;
use agstui_driving_core::{DecisionKey, PendingDecision};
pub(super) fn pending_for<'a>(
    session: &'a ActiveSession,
    key: &DecisionKey,
) -> Option<&'a PendingDecision> {
    session.pending.iter().find(|p| p.key == *key)
}

use opencode_plugin_abi::interact::Event;
pub(super) fn printable(event: &Event) -> Option<String> {
    match event {
        Event::Paste { text, .. } => Some(text.clone()),
        Event::Key(k)
            if !k.key.to_ascii_lowercase().split(['+', '-']).any(|part| {
                matches!(
                    part,
                    "ctrl" | "control" | "alt" | "cmd" | "meta" | "super" | "option"
                )
            }) =>
        {
            k.text
                .clone()
                .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
        }
        _ => None,
    }
}
