//! All send layers use the host's command IDs, including the configured
//! leader sequence and the command palette. False passes to the next layer.
use agstui_opencode_transport::READ_FAILED;
use opencode_tui::Tui;
use opentui::{
    input::KeyEvent,
    keymap::{Binding, Command, Condition, Disposer, Layer, RunResult},
};
use std::rc::Rc;

#[derive(Clone, Copy)]
pub(super) enum Delivery {
    Submit,
    Queue,
}

impl Delivery {
    fn name(self) -> &'static str {
        match self {
            Self::Submit => "prompt.submit",
            Self::Queue => "prompt.queue",
        }
    }
    pub(super) fn replay(self, ui: &Tui) {
        if ui.keymap.dispatch(self.name(), None) != RunResult::Ok {
            crate::toast_notices::show_error(ui, READ_FAILED);
        } else if matches!(self, Self::Queue) && ui.keymap.mode() == "autocomplete" {
            // OpenCode consumes Queue even when it cannot complete a server command.
            crate::toast_notices::show_error(ui, "This prompt cannot be queued");
        }
    }
}

pub(super) fn commands(
    ui: &Tui,
    handler: impl Fn(Delivery, Option<&KeyEvent>) -> bool + 'static,
) -> [Command<u32>; 2] {
    let run = Rc::new(handler);
    [Delivery::Submit, Delivery::Queue].map(|delivery| {
        let run = run.clone();
        let command = Command::new(delivery.name(), move |ctx| {
            run(delivery, ctx.event.as_ref())
        });
        let action = match delivery {
            Delivery::Submit => command,
            Delivery::Queue => command
                .title("Queue prompt")
                .category("Prompt")
                .namespace("palette"),
        };
        crate::host_commands::replace(ui, action)
    })
}

// Enter in autocomplete selects a row. The configured Queue binding is
// still a send there, so intercept just its command in that mode.
pub(super) fn bind(
    ui: &Tui,
    priority: i32,
    active: impl Fn(&Tui) -> bool + 'static,
    send: impl Fn(&Tui, Delivery) -> bool + 'static,
) -> [Disposer; 2] {
    let active = Rc::new(active);
    let layer = |mode| {
        let window = ui.weak();
        let active = active.clone();
        Layer::new()
            .priority(priority)
            .enabled(Condition::when(move || {
                window.upgrade().is_some_and(|ui| {
                    !ui.dialogs.is_open()
                        && ui.keymap.mode() == mode
                        && active(&ui)
                        && ui.textarea.borrow().as_ref().is_some_and(|area| {
                            ui.app.focused().is_some_and(|focus| focus.is(area))
                                && !area.text().trim().is_empty()
                        })
                })
            }))
    };
    let window = ui.weak();
    let [submit, queue] = commands(ui, move |delivery, _| {
        window.upgrade().is_some_and(|ui| send(&ui, delivery))
    });
    let base = layer("base")
        .binding(Binding::new("enter").cmd("prompt.submit"))
        .commands([submit, queue.clone()]);
    let popup = layer("autocomplete").command(queue);
    [base, popup].map(|layer| ui.keymap.keymap().register_layer(layer))
}

// Shadow both host commands without advertising Queue in the palette.
// Autocomplete still owns Enter for local commands such as /models.
pub(super) fn block_disconnected(
    ui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
) -> [Disposer; 2] {
    let window = ui.weak();
    let notices = source.clone();
    let disconnected = move || {
        window.upgrade().is_some_and(|ui| {
            matches!(&*ui.route(), opencode_tui::Route::Session {id} if source.send_block(id.as_str()).is_some())
        })
    };
    // The host builds the palette after it moves focus to the dialog.
    let mut commands = Layer::new()
        .priority(7)
        .enabled(Condition::when(disconnected.clone()));
    for name in [
        "prompt.submit",
        "prompt.queue",
        "session.compact",
        "session.fork",
        "switchboard.btw",
        "switchboard.approvals",
    ] {
        let window = ui.weak();
        let source = notices.clone();
        let action = Command::new(name, move |_| {
            let Some(ui) = window.upgrade() else {
                return false;
            };
            let opencode_tui::Route::Session { id } = &*ui.route() else {
                return false;
            };
            let Some(message) = source.send_block(id.as_str()) else {
                return false;
            };
            ui.dialogs.clear();
            if source.connection().live() {
                crate::prompt_reason::refuse(&ui, message);
            }
            true
        });
        commands = commands.command(if matches!(name, "prompt.submit" | "prompt.queue") {
            action
        } else {
            crate::host_commands::replace(ui, action)
        });
    }
    let editor = ui.weak();
    let enter = Layer::new()
        .priority(7)
        .enabled(Condition::when(move || {
            disconnected()
                && editor.upgrade().is_some_and(|ui| {
                    !ui.dialogs.is_open()
                        && ui.keymap.mode() == "base"
                        && ui.textarea.borrow().as_ref().is_some_and(|area| {
                            ui.app.focused().is_some_and(|focus| focus.is(area))
                        })
                })
        }))
        .binding(Binding::new("enter").cmd("prompt.submit"));
    [commands, enter].map(|layer| ui.keymap.keymap().register_layer(layer))
}

// Creation publishes its provisional id synchronously, before navigation runs.
pub(super) fn creating_chats(ui: &Tui) -> Vec<String> {
    ui.data.read(|state| {
        state
            .sessions()
            .into_iter()
            .filter(|s| state.is_creating(&s.id))
            .map(|s| s.id.to_string())
            .collect()
    })
}

pub(super) fn carry_typing(
    ui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
    id: &str,
    first: String,
    text: String,
) {
    source.defer_chat_typing(id, first, text);
    let owner = ui.weak();
    ui.app.defer(move |_| {
        if let Some(ui) = owner.upgrade() {
            crate::chat_recovery::restore_available(&ui, &source);
        }
    });
}

// Keep the actual editor mounted until this Enter can be admitted. A late
// answer cannot release text typed or edited after the person pressed Enter.
pub(super) fn wait_for_mode(
    ui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
) -> [Disposer; 2] {
    let gate = source.clone();
    bind(
        ui,
        6,
        move |ui| matches!(&*ui.route(),opencode_tui::Route::Session{id} if gate.mode_unconfirmed(id.as_str())),
        move |ui, delivery| {
            let route = ui.route();
            let opencode_tui::Route::Session { id } = &*route else {
                return false;
            };
            let Some(agent) = ui.local.agent() else {
                return false;
            };
            let shown = agent.id.to_string();
            let id = id.to_string();
            let epoch = crate::composer_navigation::edit_epoch(ui);
            let owner = ui.weak();
            let client = source.clone();
            let expected = shown.clone();
            ui.app.spawn(
                async move { client.confirm_prompt_mode(&id, &expected).await },
                move |_, result| {
                    let Some(ui) = owner.upgrade() else { return };
                    if !crate::host_commands::at_place(&ui, &route) {
                        return;
                    }
                    match result {
                        Err(reason) if reason == "Stopped waiting. Your prompt was not sent." => {
                            crate::toast_notices::show_error(&ui, reason)
                        }
                        Err(reason) => crate::prompt_reason::refuse(&ui, reason),
                        Ok(())
                            if !ui.dialogs.is_open()
                                && ui.local.agent().is_some_and(|a| a.id.as_str() == shown)
                                && epoch == crate::composer_navigation::edit_epoch(&ui) =>
                        {
                            delivery.replay(&ui)
                        }
                        Ok(()) => crate::prompt_reason::refuse(
                            &ui,
                            "The draft changed. Press Enter to send.",
                        ),
                    }
                },
            );
            true
        },
    )
}

pub(super) fn wait_for_stop(
    ui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) -> [Disposer; 2] {
    use crate::prompt_wait::PromptWait;
    struct Held {
        wait: Rc<PromptWait>,
        id: String,
        turn: String,
        command_id: String,
        epoch: Option<u64>,
        mode: Option<String>,
    }
    let pending = Rc::new(std::cell::RefCell::new(None::<Held>));
    let window = ui.weak();
    let current = pending.clone();
    let state = handle.clone();
    let client = source.clone();
    ui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| {
            let Some(ui) = window.upgrade() else {
                return;
            };
            let Some(held) = current.take() else {
                return;
            };
            if !held.wait.active()
                || !matches!(&*ui.route(),opencode_tui::Route::Session{id} if id.as_str()==held.id)
                || ui.dialogs.is_open()
            {
                return;
            }
            if let Some(reason) = client.prompt_loss_reason(Some(&held.id)) {
                if held.wait.finish() {
                    crate::toast_notices::show_error(&ui, reason);
                }
                return;
            }
            use agstui_switchboard_plugin::StopProgress;
            match state
                .state()
                .stop_progress(&held.id, &held.turn, &held.command_id)
            {
                StopProgress::Ended => {}
                StopProgress::Waiting => {
                    current.replace(Some(held));
                    return;
                }
                StopProgress::Failed(reason) => {
                    if held.wait.finish() {
                        crate::prompt_reason::refuse(&ui, reason);
                    }
                    return;
                }
                StopProgress::Changed => {
                    if held.wait.finish() {
                        crate::prompt_reason::refuse(&ui, "The turn changed. Press Enter to send.");
                    }
                    return;
                }
            }
            if held.wait.finish() {
                if held.epoch == crate::composer_navigation::edit_epoch(&ui)
                    && held.mode == ui.local.agent().map(|a| a.id.to_string())
                    && ui
                        .textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|a| a.text() == held.wait.text)
                {
                    Delivery::Submit.replay(&ui);
                } else {
                    crate::prompt_reason::refuse(
                        &ui,
                        "The draft or mode changed. Press Enter to send.",
                    );
                }
            }
        });
    let gate = handle.clone();
    bind(
        ui,
        8,
        move |ui| matches!(&*ui.route(),opencode_tui::Route::Session{id} if gate.state().stopping_turn(id.as_str()).is_some()),
        move |ui, delivery| {
            if matches!(delivery, Delivery::Queue) {
                return false;
            }
            let route = ui.route();
            let opencode_tui::Route::Session { id } = &*route else {
                return false;
            };
            let Some((turn, command_id)) = handle.state().stopping_turn(id.as_str()) else {
                return false;
            };
            let Some(text) = ui.textarea.borrow().as_ref().map(|a| a.text()) else {
                return false;
            };
            pending.replace(Some(Held {
                wait: PromptWait::stopping(ui, &source, &handle, text, id.to_string()),
                id: id.to_string(),
                turn,
                command_id,
                epoch: crate::composer_navigation::edit_epoch(ui),
                mode: ui.local.agent().map(|a| a.id.to_string()),
            }));
            true
        },
    )
}
