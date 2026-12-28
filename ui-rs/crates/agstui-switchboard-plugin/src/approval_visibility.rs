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

#[derive(Default)]
pub(super) struct DecisionGate {
    shown_at: Option<u64>,
    pub needs_review: bool,
}
impl DecisionGate {
    pub fn hide(&mut self, empty: bool) {
        self.shown_at = None;
        self.needs_review |= empty;
    }
    pub fn show(&mut self, state: &SwitchboardPluginState, changed: bool) {
        if changed || self.shown_at.is_none() {
            self.shown_at = state.clock.as_ref().map(|now| now());
        }
    }
    pub fn ready(&self, state: &SwitchboardPluginState) -> bool {
        !self.needs_review
            && self
                .shown_at
                .zip(state.clock.as_ref())
                .is_some_and(|(start, now)| now().saturating_sub(start) >= 700)
    }
}
