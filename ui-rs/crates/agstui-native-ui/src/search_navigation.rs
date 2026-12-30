//! Resolve search hits and restore the requested viewport after transcript reload.
use super::focus;
use adapter_api::generated::SessionMessageInfo;
use agentstudio_gateway_contract::session_contract::SessionRef;
use agstui_opencode_transport::{JumpRefusal, SearchJump, SwitchboardTransport};
use agstui_switchboard_plugin::PluginHandle;
use opencode_tui::{
    Route, Tui,
    routes::session::messages::list::{Part, RowKey, ScrollAnchor},
};
use std::sync::Arc;

pub(super) fn jump(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: PluginHandle,
    target: SessionRef,
    hit: Option<SearchJump>,
) {
    if transport.with_driving_core(|c| c.active_focus() == Some(&target)) {
        reload(tui, &transport, &target, hit, handle);
    } else if let Some(hit) = hit {
        focus(
            tui,
            transport,
            handle,
            target.session_id.clone(),
            Some((target, hit)),
        );
    } else {
        crate::toast_notices::show_error(tui, "This chat is no longer available.");
    }
}
pub(super) fn reload(
    tui: &Tui,
    transport: &Arc<SwitchboardTransport>,
    target: &SessionRef,
    hit: Option<SearchJump>,
    handle: PluginHandle,
) {
    let Some(hit) = hit else {
        if transport.with_projection(|p| !p.revoked()) == Some(true) {
            show_loaded(tui, transport.clone(), target.clone(), None, handle);
        } else {
            crate::toast_notices::show_error(tui, "Couldn’t reload this chat.");
        }
        return;
    };
    let item_id = match &hit {
        SearchJump::Around(hit) | SearchJump::NewestThroughHit(hit) => hit.item_id.clone(),
    };
    let route = tui.route();
    let weak = tui.weak();
    let transport = Arc::clone(transport);
    let target = target.clone();
    tui.app.spawn(
        async move {
            let opened = hit.open(&transport, &target).await;
            (transport, target, opened)
        },
        move |_, (transport, target, opened)| {
            handle.state().refresh();
            let Some(tui) = weak
                .upgrade()
                .filter(|ui| crate::host_commands::at_place(ui, &route))
            else {
                return;
            };
            match opened {
                // The messages on screen make way only now that the hit's page is here.
                Ok(()) => show_loaded(&tui, transport, target, Some(item_id), handle),
                Err(JumpRefusal::MovedOn) => {
                    if matches!(&*tui.route(), Route::Session{id} if id.as_str()==target.session_id)
                    {
                        crate::toast_notices::show_error(
                            &tui,
                            "That message couldn't be opened. Search again.",
                        );
                    }
                }
                Err(refusal) => crate::toast_notices::show_error(&tui, refusal.to_string()),
            }
        },
    );
}
/// Reads the transcript again from the transport, and scrolls to `item_id` when given.
fn show_loaded(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    target: SessionRef,
    item_id: Option<String>,
    handle: PluginHandle,
) {
    let weak = tui.weak();
    let route = tui.route();
    let id = adapter_api::generated::SessionID::from(target.session_id.clone());
    let window = if let Some(item) = item_id.as_deref()
        && transport.with_projection(|p| p.newer_trimmed()) == Some(true)
    {
        let Some(window) = transport.search_window_for_item(&target, item) else {
            crate::toast_notices::show_error(tui, "That message is no longer available.");
            return;
        };
        Some(window)
    } else {
        None
    };
    let session = id.clone();
    let finish = move |loaded: Result<bool, _>| {
        handle.state().refresh();
        let Some(tui) = weak.upgrade() else { return };
        if !crate::host_commands::at_place(&tui, &route) || matches!(loaded, Ok(false)) {
            return;
        }
        if loaded.is_err() {
            crate::toast_notices::show_error(&tui, "Couldn’t load this chat.");
            return;
        }
        let anchor = if let Some(item_id) = item_id {
            let Some(message) = transport.message_stable_id_for_item(&target, &item_id) else {
                crate::toast_notices::show_error(&tui, "That message is no longer available.");
                return;
            };
            let Some(row) = tui.data.read(|state| {
                let key = state.transcript(&id)?.key(&message)?;
                Some(match state.message(&id, &message)? {
                    SessionMessageInfo::Assistant(_) => RowKey::Part(key, Part::Text(0)),
                    _ => RowKey::Message(key),
                })
            }) else {
                crate::toast_notices::show_error(&tui, "That message is no longer available.");
                return;
            };
            Some(ScrollAnchor {
                message,
                row,
                screen_y: 2.0,
                slack: 0.0,
            })
        } else {
            None
        };
        tui.tabs
            .set_scroll_anchor(&tui, id.as_str(), anchor.clone());
        tui.navigate(Route::Session { id: id.clone() });
        // Dropping the old view can save its viewport over the requested one.
        // The new view reads the anchor after its first sync.
        tui.tabs.set_scroll_anchor(&tui, id.as_str(), anchor);
    };
    if let Some(window) = window {
        tui.app.spawn(
            tui.data.message_window(&session, window, None),
            move |_, result| finish(result),
        );
    } else {
        tui.data.evict_session(&session);
        tui.app
            .spawn(tui.data.message_sync(&session), move |_, result| {
                finish(result.map(|()| true))
            });
    }
}
