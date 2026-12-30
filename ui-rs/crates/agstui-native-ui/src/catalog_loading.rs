//! Keep the transcript and editor usable while the focused session's catalog loads.
use agstui_opencode_transport::{READ_FAILED, SwitchboardTransport};
use opencode_tui::{Route, Tui};
use opentui::keymap::{Command, Condition, Disposer, Layer};
use std::{cell::RefCell, rc::Rc, sync::Arc};

const PICKERS: [&str; 3] = ["agent.list", "model.list", "variant.list"];

// An empty Home catalog would open the host's provider setup dialog.
// Resolve the outstanding location reads before deciding what to show.
pub(super) fn home_pickers(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) -> Disposer {
    let owner = tui.weak();
    let mut layer = Layer::new().priority(6).enabled(Condition::when(move || {
        owner
            .upgrade()
            .is_some_and(|ui| matches!(&*ui.route(), Route::Home) && ui.local.agent().is_none())
    }));
    for name in PICKERS {
        let window = tui.weak();
        let source = transport.clone();
        let waiting = handle.clone();
        let action = Command::new(name, move |_| {
            waiting.state().end_prompt_wait(None);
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
                        crate::toast_notices::show_error(&ui, reason);
                    } else if ui.local.agent().is_some() {
                        if !ui.dialogs.is_open() {
                            crate::host_commands::dispatch(&ui, name);
                        }
                    } else {
                        crate::toast_notices::show_error(&ui, READ_FAILED);
                    }
                },
            );
        });
        layer = layer.command(crate::host_commands::replace(tui, action));
    }
    tui.keymap.keymap().register_layer(layer)
}

pub(super) fn load(
    tui: &Tui,
    transport: Arc<SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) {
    let route = tui.route();
    let Route::Session { id } = &*route else {
        return;
    };
    let session = id.clone();
    let target = id.to_string();
    let notices = transport.clone();
    let active = route.clone();
    let requested = Rc::new(std::cell::Cell::new(None));
    let window = tui.weak();
    let current = route.clone();
    let mut layer = Layer::new().priority(6).enabled(Condition::when(move || {
        window
            .upgrade()
            .is_some_and(|ui| crate::host_commands::at_place(&ui, &current))
    }));
    for name in PICKERS {
        let pending = requested.clone();
        let waiting = handle.clone();
        let action = Command::new(name, move |_| {
            waiting.state().end_prompt_wait(None);
            pending.set(Some(name));
        });
        layer = layer.command(crate::host_commands::replace(tui, action));
    }
    let pickers = tui.keymap.keymap().register_layer(layer);
    let draft = Rc::new(RefCell::new(None));
    let pending = draft.clone();
    let picker = requested.clone();
    let source = transport.clone();
    let gate = crate::prompt_delivery::bind(
        tui,
        5,
        move |ui| crate::host_commands::at_place(ui, &active),
        move |ui, delivery| {
            if let Route::Session { id } = &*ui.route()
                && let Some(reason) = source.prompt_loss_reason(Some(id.as_str()))
            {
                crate::toast_notices::show_error(ui, reason);
            } else if let Some(area) = ui.textarea.borrow().as_ref() {
                picker.take();
                pending.replace(Some((
                    delivery,
                    crate::prompt_wait::PromptWait::begin(ui, &source, &handle, area.text()),
                )));
            } else {
                crate::toast_notices::show_error(ui, READ_FAILED);
            }
            true
        },
    );
    let window = tui.weak();
    tui.app.spawn(
        async move {
            transport.load_focused_choices(session.as_str()).await;
            transport.settled_focused_info(session.as_str()).await
        },
        move |_, info| {
            let Some(tui) = window
                .upgrade()
                .filter(|ui| crate::host_commands::at_place(ui, &route))
            else {
                return;
            };
            let Some(info) = info else {
                if draft.take().is_some_and(|(_, wait)| wait.finish()) || requested.take().is_some()
                {
                    crate::toast_notices::show_error(
                        &tui,
                        notices
                            .prompt_loss_reason(Some(&target))
                            .or_else(|| notices.catalog_notice())
                            .unwrap_or_else(|| READ_FAILED.into()),
                    );
                }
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
                            .filter(|ui| crate::host_commands::at_place(ui, &route))
                    {
                        if !ui.dialogs.is_open() {
                            crate::host_commands::dispatch(&ui, name);
                        }
                        return;
                    }
                    let Some((delivery, wait)) = draft.take() else {
                        return;
                    };
                    let Some(ui) = window
                        .upgrade()
                        .filter(|ui| crate::host_commands::at_place(ui, &route))
                    else {
                        return;
                    };
                    if !wait.finish() || ui.dialogs.is_open() {
                        return;
                    }
                    if !ui
                        .textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|area| area.text() == wait.text)
                    {
                        crate::prompt_reason::refuse(
                            &ui,
                            "Not sent. Check the draft and press Enter again.",
                        );
                        return;
                    }
                    if let Some(reason) = notices.prompt_loss_reason(Some(&target)) {
                        crate::toast_notices::show_error(&ui, reason);
                    } else if ui.local.catalog_ready()
                        && ui.local.agent().is_some()
                        && ui.local.selection().is_some()
                    {
                        if let Some(name) = crate::slash_commands::slash_name(&wait.text)
                            && notices.offers_slash(&target, name) == Some(false)
                            && !ui.keymap.commands().iter().any(|cmd| {
                                cmd.slash.as_ref().is_some_and(|s| {
                                    s.name == name || s.aliases.iter().any(|a| a == name)
                                })
                            })
                        {
                            crate::prompt_reason::refuse(
                                &ui,
                                format!("No command or skill called /{name}."),
                            );
                            return;
                        }
                        delivery.replay(&ui);
                    } else {
                        crate::prompt_reason::refuse(
                            &ui,
                            notices
                                .catalog_notice()
                                .unwrap_or_else(|| READ_FAILED.into()),
                        );
                    }
                },
            );
        },
    );
}
