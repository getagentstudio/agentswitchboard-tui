//! Finishing a background question never steals the current tab or edits its draft.
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{Route, Tui};
use std::sync::Arc;

use crate::composer_navigation::edit_epoch;

pub(super) fn send(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    parent: SessionRef,
    question: String,
) {
    use agstui_opencode_transport::SideQuestion;
    let route = tui.route();
    let epoch = edit_epoch(tui);
    let weak = tui.weak();
    let client = transport.clone();
    let origin = parent.clone();
    let ask = async move { client.ask_side_question(&origin, &question).await };
    tui.app.spawn(ask, move |_, result| {
        handle.state().finish_question(&parent);
        let Some(ui) = weak.upgrade() else { return };
        let child = match result {
            SideQuestion::Unknown => {
                crate::toast_notices::show_error(
                    &ui,
                    concat!(
                        "It isn't known yet whether the side chat was made. ",
                        "Look at your chats before you ask again."
                    ),
                );
                return;
            }
            SideQuestion::Refused(reason) => {
                crate::toast_notices::show_error(&ui, reason);
                return;
            }
            SideQuestion::Made { child, notice } => {
                if !transport.can_open_fork(&child) {
                    crate::toast_notices::show_error(
                        &ui,
                        notice.unwrap_or_else(|| {
                            "The side chat was created but couldn't be opened.".into()
                        }),
                    );
                    return;
                }
                if let Some(message) = notice {
                    crate::toast_notices::show_error(&ui, message);
                }
                child
            }
        };
        let same_parent = matches!(&*route,Route::Session{id} if id.as_str()==parent.session_id);
        let untouched = epoch.is_some()
            && edit_epoch(&ui) == epoch
            && ui
                .textarea
                .borrow()
                .as_ref()
                .is_some_and(|area| area.text().is_empty());
        if crate::host_commands::at_place(&ui, &route)
            && same_parent
            && untouched
            && !ui.dialogs.is_open()
        {
            // Publish the route now. The normal route watcher owns the asynchronous focus.
            ui.show_session(child.session_id.into());
        } else {
            opencode_tui::tabs::open(&ui, &child.session_id);
            crate::toast_notices::show_info(&ui, "Side chat ready");
        }
    });
}
