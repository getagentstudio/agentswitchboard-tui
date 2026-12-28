use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};

pub(super) fn refresh(tui: &Tui, home: &SwitchboardTransport) {
    home.publish_directory(&tui.data);
    home.clear_lost_activity(&tui.data);
    let Route::Session { id } = &*tui.route() else {
        return;
    };
    if home.mode_wait_line().is_none() && home.sending_previous_mode(id.as_str()) {
        crate::selection_recovery::restore_refused(tui, home, "");
    }
    if let Some(info) = home.take_reported_info(id.as_str()) {
        tui.data.remember(info);
    }
    if let Some(running) = home.take_store_lag(id.as_str()) {
        home.restore_store(&tui.data, id.as_str(), running);
    }
    if home.take_history_replacement(id.as_str()) {
        tui.data.evict_session(id);
        drop(tui.data.message_sync(id));
    }
    let field = tui.textarea.borrow().clone();
    if !tui.dialogs.is_open()
        && let Some(field) = field.filter(|field| field.text().is_empty())
        && let Some((text, reason)) = home.take_undelivered(id.as_str())
    {
        field.set_text(&text);
        if let Some(reason) = reason {
            tui.toasts
                .error(format!("{reason} It's back in the composer."));
        }
    }
}
