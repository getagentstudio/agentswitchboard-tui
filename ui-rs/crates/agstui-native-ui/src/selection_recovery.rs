//! Reconcile OpenCode's per-session drafts with the Router's accepted choices.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use opentui::keymap::Disposer;
use std::sync::Arc;

pub(super) fn restore_refused(
    tui: &Tui,
    transport: &SwitchboardTransport,
    message: &str,
) -> Option<String> {
    let message = message.strip_prefix("Transport: ").unwrap_or(message);
    let reason = message
        .strip_prefix("Failed to switch model: ")
        .or_else(|| message.strip_prefix("Failed to switch agent: "))?;
    if let Route::Session { id } = &*tui.route()
        && let Some(info) = transport.focused_info(id.as_str())
    {
        tui.local.forget(id);
        let agent = info.agent.clone();
        tui.data.remember(info);
        if let Some(agent) = agent
            && tui.local.agents().iter().any(|a| a.id == agent)
        {
            tui.local.set_agent(agent.as_str());
        }
    }
    Some(reason.into())
}

// The Router has no operation for clearing an explicit effort. Retain the
// reported value when the editor's default variant is picked for this model.
pub(super) fn keep_effort(tui: &Tui, transport: Arc<SwitchboardTransport>) -> Disposer {
    let weak = tui.weak();
    tui.local.subscribe(move || {
        let Some(tui) = weak.upgrade() else {
            return;
        };
        let Route::Session { id } = &*tui.route() else {
            return;
        };
        let Some(selected) = tui.local.selection() else {
            return;
        };
        if selected.variant.is_some() {
            return;
        }
        if let Some(model) = transport
            .focused_info(id.as_str())
            .and_then(|info| info.model)
            && model.id == selected.model.model_id
            && model.provider_id.as_str() == selected.model.provider_id
            // The store notifies even when it normalizes "default" back to None.
            && let Some(effort) = opencode_local::model_pref::normalize_variant(model.variant.as_deref())
            && tui.local.variants().iter().any(|id| id == effort)
        {
            tui.local.set_variant(Some(effort));
        }
    })
}
