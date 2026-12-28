use agstui_driving_core::writing_book::EditorDraft;
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui, prompt::draft::Draft};
use opentui::{
    keymap::{Command, Layer},
    widget::Widget,
};
use std::{rc::Rc, sync::Arc};

pub(super) fn refresh(tui: &Tui, home: &SwitchboardTransport) {
    home.publish_directory(&tui.data);
    home.clear_lost_activity(&tui.data);
    let Route::Session { id } = &*tui.route() else {
        return;
    };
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
    restore_available(tui, home);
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
    let current = field.text();
    if item.insertion == agstui_driving_core::writing_book::Insertion::BeforeTyping {
        field.set_cursor_offset(0);
        field.insert(&item.text);
        field.set_cursor_offset(opencode_tui_ui::prompt_input::end(&field));
        let actual = field.text();
        if let Some(prefix) = actual.strip_suffix(&current) {
            client.confirm_writing(&item, prefix);
        }
        return;
    }
    // An identical pull-back is still a different piece of writing. Only a
    // late refusal can already be visible from the host's failure callback.
    if !current.is_empty() && (item.reason.is_none() || current != item.text) {
        return;
    }
    if current.is_empty() {
        if let Some(draft) = item.editor.as_ref() {
            // Restore through the host so cursor, file and paste ranges stay aligned.
            if let Some(existing) = ui.prompt.drafts.take(session) {
                ui.prompt.drafts.save(session, existing);
                return;
            }
            ui.prompt.drafts.save(
                session,
                Draft {
                    prompt: draft.prompt.clone(),
                    cursor: draft.cursor,
                },
            );
            ui.navigate((*route).clone());
        } else {
            field.set_text(&item.text);
        }
    }
    if *route != *ui.route() {
        return;
    }
    let Some(actual) = ui
        .textarea
        .borrow()
        .as_ref()
        .filter(|area| area.is_shown())
        .map(|area| area.text())
    else {
        return;
    };
    if client.confirm_writing(&item, &actual)
        && current.is_empty()
        && let Some(reason) = item.reason
    {
        ui.toasts
            .error(format!("{reason} It's back in the composer."));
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
                ui.toasts
                    .error("Clear the composer before restoring a draft.");
            } else {
                // Keep browsing and deletion available. The vendor removes a
                // selection before calling us, so put it back if the field was busy.
                let owner = ui.weak();
                opencode_tui::dialogs::stash::show(
                    &ui,
                    Rc::new(move |entry| {
                        let Some(ui) = owner.upgrade() else { return };
                        let Some(prompt) = entry.get("prompt").cloned() else {
                            ui.toasts.error("That draft couldn't be read.");
                            return;
                        };
                        let owner = ui.weak();
                        ui.prompt.stash.push(&ui, prompt, move |result| {
                            if let Some(ui) = owner.upgrade() {
                                match result {
                                    Err(message) => ui.toasts.error(message),
                                    Ok(_) => ui
                                        .toasts
                                        .error("Clear the composer before restoring a draft."),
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
