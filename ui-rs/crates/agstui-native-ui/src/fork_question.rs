//! Finishing a background question never steals the current tab or edits its draft.
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_opencode_transport::SwitchboardTransport;
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{Route, Tui};
use std::{rc::Rc, sync::Arc};

pub(super) fn send(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    parent: SessionRef,
    child: Result<String, String>,
    question: String,
) {
    let child = match child {
        Ok(id) => id,
        Err(reason) => {
            transport.keep_question(parent.clone(), format!("/btw {question}"), reason);
            handle.state().finish_question(&parent);
            return;
        }
    };
    let route = tui.route();
    let weak = tui.weak();
    let client = transport.clone();
    let origin = parent.clone();
    tui.app.spawn(
        async move {
            let result = client.send_fork_question(&origin, &child, &question).await;
            (child, result)
        },
        move |_, (child, result)| {
            handle.state().finish_question(&parent);
            let Some(ui) = weak.upgrade() else { return };
            if !Rc::ptr_eq(&route, &ui.route())
                || !matches!(&*route,Route::Session{id} if id.as_str()==parent.session_id)
            {
                return;
            }
            match result {
                Ok(Some(reason)) => ui
                    .toasts
                    .error(format!("Couldn't name the new chat. {reason}")),
                Err(reason) if reason == agstui_opencode_transport::UNKNOWN_OUTCOME => {
                    ui.toasts.error(reason)
                }
                _ => {}
            }
            crate::desktop_actions::focus(&ui, transport, handle, child, None);
        },
    );
}
