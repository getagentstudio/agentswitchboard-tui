//! Keep the transcript and editor usable while the focused session's catalog loads.
use agstui_opencode_transport::{READ_FAILED, SwitchboardTransport};
use opencode_tui::{Route, Tui};
use opentui::keymap::{Binding, Condition, Layer};
use std::{cell::RefCell, rc::Rc, sync::Arc};

pub(super) fn load(tui: &Tui, transport: Arc<SwitchboardTransport>) {
    let route = tui.route();
    let Route::Session { id } = &*route else {
        return;
    };
    let session = id.clone();
    let owner = tui.weak();
    let active = route.clone();
    let draft = Rc::new(RefCell::new(None));
    let pending = draft.clone();
    let editor = tui.weak();
    let gate = tui.keymap.keymap().register_layer(
        Layer::new()
            .priority(5)
            .enabled(Condition::when(move || {
                owner.upgrade().is_some_and(|ui| {
                    Rc::ptr_eq(&active, &ui.route())
                        && !ui.dialogs.is_open()
                        && ui.keymap.mode() == "base"
                        && ui.textarea.borrow().as_ref().is_some_and(|area| {
                            ui.app.focused().is_some_and(|focus| focus.is(area))
                                && !area.text().trim().is_empty()
                        })
                })
            }))
            .binding(Binding::new("enter").run(move |_| {
                *pending.borrow_mut() = editor
                    .upgrade()
                    .and_then(|ui| ui.textarea.borrow().as_ref().map(|area| area.text()));
            })),
    );
    let window = tui.weak();
    tui.app.spawn(
        async move {
            transport.load_focused_choices(session.as_str()).await;
            transport.focused_info(session.as_str())
        },
        move |_, info| {
            let Some(tui) = window
                .upgrade()
                .filter(|ui| Rc::ptr_eq(&ui.route(), &route))
            else {
                return;
            };
            let Some(info) = info else {
                tui.toasts.error(READ_FAILED);
                return;
            };
            let directory = (&info.location).into();
            tui.data.remember(info);
            SwitchboardTransport::prepare_catalog(&tui.data, &directory);
            let reads = opencode_tui::prompt::metadata::sync(&tui.data, &directory);
            let window = tui.weak();
            tui.app.spawn(
                async move {
                    for read in reads {
                        let _ = read.await;
                    }
                },
                move |_, ()| {
                    drop(gate);
                    let Some(text) = draft.take() else {
                        return;
                    };
                    let Some(ui) = window
                        .upgrade()
                        .filter(|ui| Rc::ptr_eq(&ui.route(), &route))
                    else {
                        return;
                    };
                    if !ui
                        .textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|area| area.text() == text)
                        || ui.dialogs.is_open()
                    {
                        return;
                    }
                    if ui.local.catalog_ready()
                        && ui.local.agent().is_some()
                        && ui.local.selection().is_some()
                    {
                        ui.keymap.dispatch("prompt.submit", None);
                    } else {
                        ui.toasts.error(READ_FAILED);
                    }
                },
            );
        },
    );
}
