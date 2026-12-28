//! Enter on a closed chat is one reopen. Keep the editor intact until its receipt.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use opentui::keymap::{Binding, Condition, Disposer, Layer};
use std::{cell::Cell, rc::Rc, sync::Arc};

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
        && !matches!(
            name,
            "compact" | "fork" | "btw" | "new" | "clear" | "close" | "archive"
        )
}

pub(super) fn bind(tui: &Tui, source: Arc<SwitchboardTransport>) -> Disposer {
    let reader = source.clone();
    let window = tui.weak();
    let action = tui.weak();
    let opening = Rc::new(Cell::new(false));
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
            ui.toasts.error("This chat is already opening.");
            return;
        }
        if ui.keymap.mode() == "autocomplete" {
            ui.keymap.dispatch("prompt.autocomplete.hide", None);
        }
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
                let Some(ui) = weak.upgrade().filter(|ui| Rc::ptr_eq(&route, &ui.route())) else {
                    return;
                };
                if let Err(reason) = result {
                    ui.toasts.error(reason);
                    return;
                }
                if epoch.is_some()
                    && epoch == crate::composer_navigation::edit_epoch(&ui)
                    && !draft.trim().is_empty()
                    && !ui.dialogs.is_open()
                    && ui
                        .textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|field| field.text() == draft)
                {
                    crate::prompt_delivery::Delivery::Submit.replay(&ui);
                }
            },
        );
    });
    tui.keymap
        .keymap()
        .register_layer(Layer::new().priority(10).enabled(enabled).binding(enter))
}
