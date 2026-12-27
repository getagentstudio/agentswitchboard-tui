//! Keep the transcript and editor usable while the focused session's catalog loads.
use agstui_opencode_transport::{READ_FAILED, SwitchboardTransport};
use opencode_tui::{Route, Tui};
use opentui::keymap::{Binding, Command, Condition, Disposer, Layer};
use std::{cell::RefCell, rc::Rc, sync::Arc};

const PICKERS: [&str; 3] = ["agent.list", "model.list", "variant.list"];

// An empty Home catalog would open the host's provider setup dialog.
// Resolve the outstanding location reads before deciding what to show.
pub(super) fn home_pickers(tui: &Tui, transport: Arc<SwitchboardTransport>) -> Disposer {
    let owner = tui.weak();
    let mut layer = Layer::new().priority(6).enabled(Condition::when(move || {
        owner
            .upgrade()
            .is_some_and(|ui| matches!(&*ui.route(), Route::Home) && ui.local.agent().is_none())
    }));
    for name in PICKERS {
        let window = tui.weak();
        let source = transport.clone();
        layer = layer.command(Command::new(name, move |_| {
            let Some(ui) = window.upgrade() else { return };
            let location = opencode_tui::features::location::active(&ui);
            let reads = opencode_tui::prompt::metadata::sync(&ui.data, &location);
            let next = source.clone();
            let owner = ui.weak();
            ui.app.spawn(
                async move {
                    for read in reads {
                        let _ = read.await;
                    }
                },
                move |_, ()| {
                    let Some(ui) = owner
                        .upgrade()
                        .filter(|ui| matches!(&*ui.route(), Route::Home))
                    else {
                        return;
                    };
                    if let Some(reason) = next.catalog_notice() {
                        ui.toasts.error(reason);
                    } else if ui.local.agent().is_some() {
                        ui.keymap.dispatch(name, None);
                    } else {
                        ui.toasts.error(READ_FAILED);
                    }
                },
            );
        }));
    }
    tui.keymap.keymap().register_layer(layer)
}

pub(super) fn load(tui: &Tui, transport: Arc<SwitchboardTransport>) {
    let route = tui.route();
    let Route::Session { id } = &*route else {
        return;
    };
    let session = id.clone();
    let owner = tui.weak();
    let active = route.clone();
    let requested = Rc::new(std::cell::Cell::new(None));
    let window = tui.weak();
    let current = route.clone();
    let mut layer = Layer::new().priority(6).enabled(Condition::when(move || {
        window
            .upgrade()
            .is_some_and(|ui| Rc::ptr_eq(&current, &ui.route()))
    }));
    for name in PICKERS {
        let pending = requested.clone();
        layer = layer.command(Command::new(name, move |_| pending.set(Some(name))));
    }
    let pickers = tui.keymap.keymap().register_layer(layer);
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
                    drop(pickers);
                    if let Some(name) = requested.take()
                        && let Some(ui) = window
                            .upgrade()
                            .filter(|ui| Rc::ptr_eq(&ui.route(), &route))
                    {
                        ui.keymap.dispatch(name, None);
                        return;
                    }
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
                        // Replay Enter through key capture so the upload keeps
                        // its draft even when the catalog held the original key.
                        if let Some(enter) = opentui::input::KeyEvent::from_shortcut("enter") {
                            ui.app.dispatch(opentui::input::Event::Key(enter));
                        }
                    } else {
                        ui.toasts.error(READ_FAILED);
                    }
                },
            );
        },
    );
}
