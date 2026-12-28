use super::{Hold, Route, Tui};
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
