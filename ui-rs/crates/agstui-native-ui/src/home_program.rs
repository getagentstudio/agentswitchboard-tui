use super::{Hold, HomeSend, Route, SwitchboardTransport, Tui};

pub(super) fn reset_start_mode(ui: &Tui, hold: &HomeSend) {
    let Some(model) = ui.local.agent().and_then(|row| row.model) else {
        return;
    };
    hold.agent.replace(Some(super::CarriedAgent {
        provider: model.provider_id.0,
        target: hold.source.home_target(),
    }));
    apply_home_agent(ui, &hold.source, hold);
}

// Home lists the start mode first for each provider. Carry only the
// provider, never the previous chat's combined agent and mode label.
pub(super) fn apply_home_agent(ui: &Tui, source: &SwitchboardTransport, hold: &HomeSend) {
    if !matches!(*ui.route(), Route::Home) || !source.home_is_current() {
        return;
    }
    let Some(agent) = hold.agent.take() else {
        return;
    };
    let target = source.home_target();
    if agent
        .target
        .as_ref()
        .zip(target.as_ref())
        .is_some_and(|(before, now)| !before.permits(now))
    {
        return;
    }
    if target.is_some()
        && let Some(start) = source.home_start_agent(&agent.provider)
        && ui.local.agents().iter().any(|row| row.id.as_str() == start)
        && !source.mode_requires_approval(&start)
    {
        ui.local.set_agent(&start);
    } else if source.prompt_loss_reason(None).is_none() {
        hold.agent.replace(Some(agent));
    }
}

pub(super) struct RejectedChoice {
    pub(super) reason: String,
    pub(super) agent: String,
    pub(super) epoch: Option<u64>,
}

// The host also accepts model changes outside its picker. A change and
// Enter may arrive together. Never submit the fallback for that gesture.
pub(super) fn guard_program(ui: &Tui, hold: &Hold) {
    if !matches!(&*ui.route(), Route::Home) {
        return;
    }
    let Some(row) = ui.local.agent() else { return };
    let Some(agent) = row.model else {
        return;
    };
    let Some(mut model) = ui.local.current() else {
        return;
    };
    if agent.id != "default" || model.provider_id == agent.provider_id.as_str() {
        hold.rejected
            .borrow_mut()
            .take_if(|rejected| rejected.agent != row.id.as_str() || model.model_id != "default");
        return;
    }
    let other = ui.local.provider(&model.provider_id);
    model.provider_id = agent.provider_id.0;
    model.model_id = agent.id;
    if ui.local.model_info(&model).is_none() {
        return;
    }
    let reason = other.map_or_else(
        || "Choose a model from this session's agent.".to_owned(),
        |row| format!("This model is {0}'s. Choose {0} first.", row.name),
    );
    ui.local.set(&model, false);
    hold.rejected.replace(Some(RejectedChoice {
        reason,
        agent: row.id.to_string(),
        epoch: crate::composer_navigation::edit_epoch(ui),
    }));
}
