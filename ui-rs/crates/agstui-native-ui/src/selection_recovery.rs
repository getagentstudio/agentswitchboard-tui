//! Reconcile OpenCode's per-session drafts with the Router's accepted choices.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use opentui::keymap::Disposer;
use std::{rc::Rc, sync::Arc};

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

#[path = "choice_commands.rs"]
mod choice_commands;
pub(super) use choice_commands::pick_agent;

// Catalog delivery can interleave with a location change or arrive twice.
// Every notification projects intent again. None can create a pick.
pub(super) fn keep_effort(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    on_home_pick: Rc<dyn Fn()>,
) -> [Disposer; 2] {
    let commands = choice_commands::install(tui, transport.clone(), on_home_pick);
    let weak = tui.weak();
    let missing = std::cell::RefCell::new(None);
    let restoring = std::cell::Cell::new(false);
    let listener = tui.local.subscribe(move || {
        if restoring.replace(true) {
            return;
        }
        if let Some(ui) = weak.upgrade() {
            reconcile(&ui, &transport, &missing);
        }
        restoring.set(false);
    });
    [commands, listener]
}

fn reconcile(
    tui: &Tui,
    transport: &SwitchboardTransport,
    missing: &std::cell::RefCell<Option<String>>,
) {
    let Some(agent) = tui.local.agent() else {
        return;
    };
    let route = tui.route();
    let Route::Session { id } = &*route else {
        if matches!(*route, Route::Home)
            && let Some(configured) = agent.model
            && configured.id == "default"
        {
            restore_home(tui, transport, &configured.provider_id.0, missing);
        }
        return;
    };
    let Some(selected) = tui.local.selection() else {
        return;
    };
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
    }
    let Some(selected) = tui.local.selection() else {
        return;
    };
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
}

fn restore_home(
    tui: &Tui,
    source: &SwitchboardTransport,
    provider: &str,
    missing: &std::cell::RefCell<Option<String>>,
) {
    let (model, effort) = source.home_choice(provider).unwrap_or_default();
    if apply_home_choice(tui, provider, model, effort).is_some() {
        if source.home_offers_agent(&tui.local.agent().map(|a| a.id.0).unwrap_or_default())
            == Some(true)
            && missing.borrow().as_deref() != Some(provider)
        {
            missing.replace(Some(provider.into()));
            crate::toast_notices::show_error(
                tui,
                "That choice isn't offered now, so the agent will choose.",
            );
        }
    } else {
        missing.take();
    }
}

pub(super) enum MissingChoice {
    Model,
    Effort,
}

pub(super) fn apply_home_choice(
    tui: &Tui,
    provider: &str,
    model: Option<String>,
    effort: Option<String>,
) -> Option<MissingChoice> {
    use opencode_local::model_pref::Model;
    let mut desired = Model::new(provider, model.as_deref().unwrap_or("default"));
    let unavailable = tui.local.model_info(&desired).is_none();
    if unavailable {
        desired.model_id = "default".into();
        if tui.local.model_info(&desired).is_none() {
            return model.map(|_| MissingChoice::Model);
        }
    }
    if tui.local.current().as_ref() != Some(&desired) {
        tui.local.set(&desired, false);
    }
    let offered = tui.local.variants();
    let effort = effort.as_deref().filter(|e| *e != "default");
    let applicable = effort.filter(|v| !unavailable && offered.iter().any(|item| item == v));
    if tui.local.variant().as_deref() != applicable {
        tui.local.set_variant(applicable);
    }
    if unavailable {
        Some(MissingChoice::Model)
    } else {
        (applicable != effort).then_some(MissingChoice::Effort)
    }
}
