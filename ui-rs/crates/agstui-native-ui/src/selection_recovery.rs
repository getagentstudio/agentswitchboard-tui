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

// Both the effort picker and model/agent changes notify this store.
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
        let Some(agent) = tui.local.agent() else {
            return;
        };
        let durable = tui.data.read(|state| {
            state
                .session(id)
                .and_then(|s| s.model.as_ref())
                .map(|m| m.id.clone())
        });
        if let Some(model) = transport.composer_model(
            id.as_str(),
            &selected.model.provider_id,
            agent.id.as_str(),
            &selected.model.model_id,
            durable.as_deref(),
        ) {
            let mut next = selected.model;
            next.model_id = model;
            if tui.local.model_info(&next).is_some() {
                tui.local.set(&next, false);
            }
            return;
        }
        let variant = transport.draft_variant(
            id.as_str(),
            &selected.model.provider_id,
            &selected.model.model_id,
            agent.id.as_str(),
            &tui.local.variants(),
            selected.variant.as_deref(),
        );
        if selected.variant != variant {
            tui.local.set_variant(variant.as_deref());
        }
    })
}
