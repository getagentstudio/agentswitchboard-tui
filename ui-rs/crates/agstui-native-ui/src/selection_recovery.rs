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
    if let Route::Session { id } = &*tui.route()
        && transport.take_selection_refusal(id.as_str())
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
        // Only clean up the host envelope after the transport classified the refusal.
        let body = message.strip_prefix("Transport: ").unwrap_or(message);
        return Some(
            body.strip_prefix("Failed to switch model: ")
                .or_else(|| body.strip_prefix("Failed to switch agent: "))
                .unwrap_or(body)
                .into(),
        );
    }
    None
}

// Both the effort picker and model/agent changes notify this store.
pub(super) fn keep_effort(tui: &Tui, transport: Arc<SwitchboardTransport>) -> Disposer {
    let weak = tui.weak();
    let home = std::cell::RefCell::new(std::collections::HashMap::<
        String,
        opencode_tui::local::Selection,
    >::new());
    let active = std::cell::RefCell::new(None::<(String, String)>);
    let restoring = std::cell::Cell::new(false);
    tui.local.subscribe(move || {
        if restoring.get() {
            return;
        }
        let Some(tui) = weak.upgrade() else {
            return;
        };
        let Some(selected) = tui.local.selection() else {
            return;
        };
        let Some(agent) = tui.local.agent() else {
            return;
        };
        let route = tui.route();
        let Route::Session { id } = &*route else {
            if matches!(&*route, Route::Home) {
                let Some(configured) = agent.model else {
                    return;
                };
                let provider = configured.provider_id.0;
                // OpenCode keys new-session models by location and agent. Resolving
                // the launch placeholder gives the same offer a fresh key.
                let directory = opencode_tui::features::location::active(&tui).directory;
                let previous = active.replace(Some((agent.id.to_string(), directory.clone())));
                let changed = previous.is_none_or(|(prior, folder)| {
                    prior != agent.id.as_str()
                        || (folder == agstui_opencode_transport::UNREPORTED_FOLDER
                            && folder != directory)
                });
                if transport.home_offers_agent(agent.id.as_str()) != Some(true) {
                    return;
                }
                let last = home.borrow().get(&provider).cloned();
                if changed
                    && let Some(choice) = last
                    && tui.local.model_info(&choice.model).is_some()
                {
                    restoring.set(true);
                    if selected.model != choice.model {
                        tui.local.set(&choice.model, false);
                    }
                    if tui.local.selection().is_some_and(|now| {
                        now.model == choice.model && now.variant != choice.variant
                    }) && choice
                        .variant
                        .as_ref()
                        .is_none_or(|v| tui.local.variants().contains(v))
                    {
                        tui.local.set_variant(choice.variant.as_deref());
                    }
                    restoring.set(false);
                }
                if let Some(current) = tui.local.selection()
                    && current.model.provider_id == provider
                {
                    home.borrow_mut().insert(provider, current);
                }
            }
            return;
        };
        active.take();
        if let Some(model) = transport.composer_model(
            id.as_str(),
            &selected.model.provider_id,
            agent.id.as_str(),
            &selected.model.model_id,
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
