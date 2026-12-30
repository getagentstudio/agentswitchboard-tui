//! Enter submits once both the reopen receipt and the live transcript have arrived.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use opentui::keymap::{Binding, Condition, Disposer, Layer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

struct ReopenedDraft {
    route: Rc<Route>,
    epoch: u64,
    text: String,
}

fn resume_enter(ui: &Tui, source: &SwitchboardTransport, waiting: &RefCell<Option<ReopenedDraft>>) {
    let Some(draft) = waiting.take() else {
        return;
    };
    let Route::Session { id } = &*draft.route else {
        return;
    };
    if !crate::host_commands::at_place(ui, &draft.route) || ui.dialogs.is_open() {
        return;
    }
    if crate::composer_navigation::edit_epoch(ui) != Some(draft.epoch)
        || !ui
            .textarea
            .borrow()
            .as_ref()
            .is_some_and(|field| field.text() == draft.text)
        || source.chat_closed(id.as_str())
    {
        crate::prompt_reason::refuse(ui, "Not sent. Check the chat and press Enter again.");
        return;
    }
    let connection = source.read_chat(|_, _, connection, _, _, accepted| {
        accepted
            .filter(|target| target.session_id == id.as_str())
            .map(|_| connection)
    });
    match connection {
        Some(agstui_driving_core::ChatConnection::Returning { .. }) => {
            waiting.replace(Some(draft));
        }
        Some(agstui_driving_core::ChatConnection::Live) => {
            crate::prompt_delivery::Delivery::Submit.replay(ui)
        }
        _ => crate::toast_notices::show_error(
            ui,
            "Not sent. Check the connection and press Enter again.",
        ),
    }
}

fn in_closed_editor(ui: &Tui, source: &SwitchboardTransport) -> bool {
    let Route::Session { id } = &*ui.route() else {
        return false;
    };
    if ui.dialogs.is_open()
        || !matches!(ui.keymap.mode().as_str(), "base" | "autocomplete")
        || !source.chat_closed(id.as_str())
    {
        return false;
    }
    let Some(field) = ui.textarea.borrow().clone() else {
        return false;
    };
    if !ui.app.focused().is_some_and(|focus| focus.is(&field)) {
        return false;
    }
    let text = field.text();
    let Some(name) = crate::slash_commands::slash_name(&text) else {
        return true;
    };
    // Local commands still own their own Enter. An offered skill is a prompt.
    source.offers_slash(id.as_str(), name) == Some(true)
        && !ui.keymap.commands().iter().any(|cmd| {
            cmd.slash
                .as_ref()
                .is_some_and(|s| s.name == name || s.aliases.iter().any(|alias| alias == name))
        })
}

pub(super) fn bind(tui: &Tui, source: Arc<SwitchboardTransport>) -> Disposer {
    let reader = source.clone();
    let window = tui.weak();
    let action = tui.weak();
    let opening = Rc::new(Cell::new(false));
    let waiting = Rc::new(RefCell::new(None));
    let resume = waiting.clone();
    let mounted = tui.weak();
    let follow = source.clone();
    tui.app
        .on_message(move |_, _: &crate::desktop_actions::Refresh| {
            if let Some(ui) = mounted.upgrade() {
                resume_enter(&ui, &follow, &resume);
            }
        });
    let enabled = Condition::when(move || {
        window
            .upgrade()
            .is_some_and(|ui| in_closed_editor(&ui, &reader))
    });
    let enter = Binding::new("enter").run(move |_| {
        let Some(ui) = action.upgrade() else { return };
        let route = ui.route();
        let Route::Session { id } = &*route else {
            return;
        };
        if opening.replace(true) {
            crate::toast_notices::show_error(&ui, "This chat is already opening.");
            return;
        }
        if ui.keymap.mode() == "autocomplete" {
            ui.keymap.dispatch("prompt.autocomplete.hide", None);
        }
        waiting.take();
        let resume = waiting.clone();
        let follow = source.clone();
        let pending = opening.clone();
        let id = id.to_string();
        let epoch = crate::composer_navigation::edit_epoch(&ui);
        let draft = ui
            .textarea
            .borrow()
            .as_ref()
            .map(|field| field.text())
            .unwrap_or_default();
        let client = source.clone();
        let weak = ui.weak();
        ui.app.spawn(
            async move { client.reopen_chat(&id).await },
            move |_, result| {
                pending.set(false);
                let Some(ui) = weak
                    .upgrade()
                    .filter(|ui| crate::host_commands::at_place(ui, &route))
                else {
                    return;
                };
                if let Err(reason) = result {
                    crate::prompt_reason::refuse(&ui, reason);
                    return;
                }
                if let Some(epoch) = epoch
                    && !draft.trim().is_empty()
                {
                    resume.replace(Some(ReopenedDraft {
                        route,
                        epoch,
                        text: draft,
                    }));
                    resume_enter(&ui, &follow, &resume);
                } else if !draft.trim().is_empty() {
                    crate::prompt_reason::refuse(&ui, "Not sent. Press Enter again.");
                }
            },
        );
    });
    tui.keymap
        .keymap()
        .register_layer(Layer::new().priority(10).enabled(enabled).binding(enter))
}
