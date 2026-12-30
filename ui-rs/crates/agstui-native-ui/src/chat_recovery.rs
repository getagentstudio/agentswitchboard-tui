use agstui_driving_core::writing_book::EditorDraft;
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui, prompt::draft::Draft};
use opentui::{
    keymap::{Command, Layer},
    widget::Widget,
};
use std::{rc::Rc, sync::Arc};

pub(super) fn refresh(tui: &Tui, home: &Arc<SwitchboardTransport>) {
    home.publish_directory(&tui.data);
    let Route::Session { id } = &*tui.route() else {
        home.clear_lost_activity(&tui.data);
        return;
    };
    if let Some(info) = home.take_reported_info(id.as_str()) {
        tui.data.remember(info);
    }
    if let Some(running) = home.take_store_lag(id.as_str()) {
        home.restore_store(&tui.data, id.as_str(), running);
    }
    // A lagged projection can still name the turn that was running at close.
    home.clear_lost_activity(&tui.data);
    if home.take_history_replacement(id.as_str()) {
        tui.data.evict_session(id);
        drop(tui.data.message_sync(id));
    }
    if home.take_tail_reattached(id.as_str()) {
        settle_latest(tui, home.clone(), id.clone());
    }
    restore_available(tui, home);
}

// The transport wakes us before the store ingests the page. The first
// store-ready frame lays out the new rows, so scroll on the next one.
fn settle_latest(
    tui: &Tui,
    home: Arc<SwitchboardTransport>,
    session: adapter_api::generated::SessionID,
) {
    let route = tui.route();
    let window = tui.weak();
    tui.tabs.set_scroll_anchor(tui, session.as_str(), None);
    let mut remaining = 20;
    let mut ready = false;
    tui.app.animate(move |_, _| {
        let Some(ui) = window.upgrade() else {
            return false;
        };
        if remaining == 0
            || !Rc::ptr_eq(&route, &ui.route())
            || !home.read_chat(|_, projection, _, _, _, target| {
                target.is_some_and(|t| t.session_id == session.as_str())
                    && projection.is_some_and(|p| {
                        !p.newer_trimmed() && !p.revoked() && p.in_flight().is_none()
                    })
            })
        {
            return false;
        }
        remaining -= 1;
        if ui
            .data
            .read(|s| s.has_newer_messages(&session) || s.messages_loading(&session))
        {
            return !ready;
        }
        if !ready {
            ready = true;
            return true;
        }
        ui.tabs.set_scroll_anchor(&ui, session.as_str(), None);
        ui.keymap.dispatch("session.last", None);
        false
    });
}

/// OpenCode drops the departing editor before publishing the new route. Take its
/// complete draft before the tab-history limit or provisional deletion forgets it.
pub(super) fn park_previous(ui: &Tui, client: &SwitchboardTransport, prior: &Route) {
    let Route::Session { id } = prior else { return };
    let Some(destination) = client.editor_destination(id.as_str()) else {
        return;
    };
    if let Some(draft) = ui.prompt.drafts.take(Some(id)) {
        if let Route::Session { id: real } = &*ui.route()
            && client.is_starting(id.as_str())
            && client.real_id(id.as_str()).as_deref() == Some(real.as_str())
        {
            ui.prompt.drafts.save(Some(real), draft);
            return;
        }
        client.park_editor(
            destination,
            EditorDraft {
                prompt: draft.prompt,
                cursor: draft.cursor,
            },
        );
    }
}

fn editor_text(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub(super) fn restore_available(ui: &Tui, client: &SwitchboardTransport) {
    if ui.dialogs.is_open() {
        return;
    }
    let route = ui.route();
    let session = match &*route {
        Route::Session { id } => Some(id),
        Route::Home => None,
        Route::Plugin { .. } => return,
    };
    let Some(field) = ui.textarea.borrow().clone() else {
        return;
    };
    if !field.is_shown() || !ui.app.focused().is_some_and(|focus| focus.is(&field)) {
        return;
    }
    let Some(item) = client.waiting_writing(session.map(|id| id.as_str())) else {
        return;
    };
    use agstui_driving_core::writing_book::Insertion;
    use opencode_tui_ui::prompt_input::{end, index_at, offset_at};
    let current = editor_text(&field.text());
    let text = editor_text(&item.text);
    match &item.insertion {
        Insertion::AfterPrompt(first) if current != editor_text(first) => return,
        Insertion::EmptyEditor
            if !current.is_empty() && (item.reason.is_none() || current != text) =>
        {
            return;
        }
        _ => {}
    }
    if item.editor.is_some()
        && current.is_empty()
        && let Some(existing) = ui.prompt.drafts.take(session)
    {
        ui.prompt.drafts.save(session, existing);
        return;
    }
    // Claim before calling the editor. Change handlers may reenter recovery.
    if !client.confirm_writing(&item, &item.text) {
        return;
    }
    if let Some(reason) = item.reason {
        let message = format!("{reason} It's back in the composer.");
        if client
            .prompt_loss_reason(session.map(|id| id.as_str()))
            .is_none()
            && let Some(handle) = agstui_switchboard_plugin::PluginHandle::for_window()
        {
            handle
                .state()
                .explain_prompt(session.map(ToString::to_string), &text, &message);
        }
        crate::toast_notices::show_error(ui, message);
    }
    match item.insertion {
        Insertion::BeforeTyping => {
            let caret = index_at(&field, field.cursor_offset());
            let _ = field.view().clear_selection();
            field.set_cursor_offset(0);
            field.insert(&text);
            let inserted = field.text().len().saturating_sub(current.len());
            field.set_cursor_offset(offset_at(&field, caret.saturating_add(inserted)));
        }
        Insertion::AfterPrompt(_) => {
            let _ = field.view().clear_selection();
            field.set_cursor_offset(end(&field));
            field.insert(&text);
        }
        Insertion::EmptyEditor if current.is_empty() => {
            if let Some(mut draft) = item.editor {
                if let Some(content) = draft.prompt.get_mut("text") {
                    *content = text.into();
                }
                ui.prompt.drafts.save(
                    session,
                    Draft {
                        prompt: draft.prompt,
                        cursor: draft.cursor,
                    },
                );
                ui.navigate((*route).clone());
            } else {
                field.set_text(text);
            }
        }
        Insertion::EmptyEditor => {}
    }
}

pub(super) fn install(ui: &Tui, client: Arc<SwitchboardTransport>) {
    // Recheck when a modal closes or the occupied field is cleared. A backend
    // wake alone is insufficient: the reply may predate both events.
    let owner = ui.weak();
    let mut covered_home = None;
    let pending = Rc::new(std::cell::Cell::new(false));
    ui.app.on_layout_changed(move |cx, _, _| {
        let Some(ui) = owner.upgrade() else { return };
        let route = ui.route();
        if ui.dialogs.is_open() {
            if covered_home.is_none() {
                // Investigate can start on Home or from a different chat. Keep
                // the unmounted rich draft as well as the visible caret.
                let before = if matches!(&*route, Route::Home) {
                    ui.textarea
                        .borrow()
                        .as_ref()
                        .map(|area| (area.text(), area.cursor_offset(), None))
                } else {
                    ui.prompt.drafts.take(None).and_then(|draft| {
                        ui.prompt.drafts.save(None, draft.clone());
                        let text = draft.prompt.get("text")?.as_str()?.to_owned();
                        Some((text, draft.cursor, Some(draft)))
                    })
                };
                if let Some((text, cursor, draft)) = before.filter(|(text, _, _)| !text.is_empty())
                {
                    covered_home = Some((route, text, cursor, draft));
                }
            }
            return;
        }
        if let Some((prior, text, cursor, draft)) = covered_home.take()
            && matches!(&*route, Route::Home)
            && !Rc::ptr_eq(&prior, &route)
            && let Some(area) = ui.textarea.borrow().clone()
            && area.text() != text
            // Only the replacement made by OpenCode's error-details dialog.
            && area.text().starts_with("Investigate why this OpenCode component failed in the current project.\n\n")
        {
            // A diagnostic replaces the remounted Home draft in one callback.
            // Return the displaced text only after the person frees Home.
            client.defer_home_text(area.text());
            if let Some(draft) = draft {
                area.set_text("");
                ui.prompt.drafts.save(None, draft);
                let owner = ui.weak();
                cx.app().defer(move |_| {
                    if let Some(ui) = owner.upgrade()
                        && crate::host_commands::at_place(&ui, &route)
                        && ui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|a| a.text().is_empty())
                    {
                        ui.navigate(Route::Home);
                    }
                });
                return;
            }
            area.set_text(&text);
            area.set_cursor_offset(cursor);
        }
        if pending.replace(true) {
            return;
        }
        let owner = ui.weak();
        let client = client.clone();
        let pending = pending.clone();
        cx.app().defer(move |_| {
            if let Some(ui) = owner.upgrade()
                && crate::host_commands::at_place(&ui, &route)
            {
                restore_available(&ui, &client);
            }
            pending.set(false);
        });
    });

    let mut layer = Layer::new().priority(5);
    for name in ["prompt.stash.pop", "prompt.stash.list"] {
        let owner = ui.weak();
        let guard = Command::new(name, move |_| {
            let Some(ui) = owner.upgrade() else {
                return false;
            };
            if ui
                .textarea
                .borrow()
                .as_ref()
                .is_none_or(|area| area.text().is_empty())
            {
                return false;
            }
            if name == "prompt.stash.pop" {
                crate::toast_notices::show_error(
                    &ui,
                    "Clear the composer before restoring a draft.",
                );
            } else {
                // Keep browsing and deletion available. The vendor removes a
                // selection before calling us, so put it back if the field was busy.
                let owner = ui.weak();
                opencode_tui::dialogs::stash::show(
                    &ui,
                    Rc::new(move |entry| {
                        let Some(ui) = owner.upgrade() else { return };
                        let Some(prompt) = entry.get("prompt").cloned() else {
                            crate::toast_notices::show_error(&ui, "That draft couldn't be read.");
                            return;
                        };
                        let owner = ui.weak();
                        ui.prompt.stash.push(&ui, prompt, move |result| {
                            if let Some(ui) = owner.upgrade() {
                                match result {
                                    Err(message) => crate::toast_notices::show_error(&ui, message),
                                    Ok(_) => crate::toast_notices::show_error(
                                        &ui,
                                        "Clear the composer before restoring a draft.",
                                    ),
                                }
                            }
                        });
                    }),
                );
            }
            true
        });
        layer = layer.command(crate::host_commands::replace(ui, guard));
    }
    ui.keymap.keymap().register_layer(layer).forget();
}
