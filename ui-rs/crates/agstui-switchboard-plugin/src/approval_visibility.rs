use crate::{ActiveSession, SwitchboardPluginState};
use agstui_driving_core::{DecisionKey, PendingDecision};
pub(super) fn pending_for<'a>(
    session: &'a ActiveSession,
    key: &DecisionKey,
) -> Option<&'a PendingDecision> {
    session.pending.iter().find(|p| p.key == *key)
}
pub(super) fn approval_input_paused(
    session: &ActiveSession,
    state: &SwitchboardPluginState,
) -> bool {
    session.approvals_fenced || state.interaction().reconnect.as_ref() == Some(&session.target)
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
