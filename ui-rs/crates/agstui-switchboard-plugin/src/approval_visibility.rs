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
