use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{Route, Tui};

pub(super) fn clear() {
    if let Some(handle) = PluginHandle::for_window() {
        handle.state().clear_prompt_reason();
    }
}
pub(super) fn remember(ui: &Tui, message: &str) {
    let session = match &*ui.route() {
        Route::Home => None,
        Route::Session { id } => Some(id.to_string()),
        Route::Plugin { .. } => return,
    };
    if let Some(handle) = PluginHandle::for_window()
        && let Some(area) = ui.textarea.borrow().as_ref()
    {
        handle
            .state()
            .explain_prompt(session, &area.text(), message);
    }
}
pub(super) fn refuse(ui: &Tui, message: impl Into<String>) {
    let message = message.into();
    remember(ui, &message);
    crate::toast_notices::show_error(ui, message);
}
