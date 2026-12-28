use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};

pub(super) fn refresh(tui: &Tui, home: &SwitchboardTransport) {
    home.clear_lost_activity(&tui.data);
    let Route::Session { id } = &*tui.route() else {
        return;
    };
    if home.take_history_replacement(id.as_str()) {
        tui.data.evict_session(id);
        drop(tui.data.message_sync(id));
    }
    let field = tui.textarea.borrow().clone();
    if !tui.dialogs.is_open()
        && let Some(field) = field.filter(|field| field.text().is_empty())
        && let Some(text) = home.take_undelivered(id.as_str())
    {
        field.set_text(&text);
        tui.toasts
            .error("This prompt didn't arrive. It's back in the composer.");
    }
}
