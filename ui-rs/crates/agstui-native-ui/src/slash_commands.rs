//! An exact typed name takes precedence over the popup's first fuzzy result.
use opencode_tui::Tui;
use opentui::keymap::{Binding, Condition, Disposer, Layer};

pub(super) fn slash_name(text: &str) -> Option<&str> {
    let name = text.strip_prefix('/')?.split(char::is_whitespace).next()?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

fn typed(tui: &Tui) -> Option<String> {
    if tui.dialogs.is_open() || !matches!(tui.keymap.mode().as_str(), "autocomplete" | "base") {
        return None;
    }
    let area = tui.textarea.borrow().as_ref()?.clone();
    if !tui.app.focused().is_some_and(|focus| focus.is(&area)) {
        return None;
    }
    let text = area.text();
    let rest = text.strip_prefix('/')?;
    (!rest.is_empty()).then(|| slash_name(&text).unwrap_or_default().to_owned())
}

pub(super) fn bind(
    tui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) -> Disposer {
    let weak = tui.weak();
    let submit = tui.weak();
    tui.keymap.keymap().register_layer(
        Layer::new()
            .priority(4)
            .enabled(Condition::when(move || {
                weak.upgrade().is_some_and(|ui| typed(&ui).is_some())
            }))
            .binding(Binding::new("enter").run(move |_| {
                let Some(ui) = submit.upgrade() else { return };
                let Some(name) = typed(&ui) else { return };
                let text = ui
                    .textarea
                    .borrow()
                    .as_ref()
                    .map(|area| area.text())
                    .unwrap_or_default();
                let bare = text.trim_end() == format!("/{name}");
                if ui.keymap.mode() == "autocomplete" {
                    ui.keymap.dispatch("prompt.autocomplete.hide", None);
                }
                if name.is_empty(){ui.keymap.dispatch("prompt.submit",None);return;}
                if name == "btw"
                    && source
                        .with_driving_core(|c| c.active_focus().cloned())
                        .is_some_and(|t| source.chat_archived(&t))
                {
                    ui.toasts
                        .error("This session is archived. You can read it or copy it.");
                    return;
                }
                if name=="btw" && matches!(&*ui.route(),opencode_tui::Route::Session{id} if handle.state().asking_question(id.as_str())){
                    ui.toasts.error("The previous question is still opening.");
                    return;
                }
                if name == "btw" && bare {
                    ui.toasts.error("Write your question after /btw.");
                    return;
                }
                if let Some(cmd) = ui.keymap.commands().into_iter().filter(|cmd| {
                    cmd.slash
                        .as_ref()
                        .is_some_and(|s| s.name == name || s.aliases.contains(&name))
                }).min_by_key(|cmd| matches!(name.as_str(), "sessions" | "search" | "find") && !cmd.id.starts_with("switchboard.")) {
                    if cmd.slash.is_some_and(|s| s.arguments) {
                        ui.keymap.dispatch("prompt.submit", None);
                    } else if bare {
                        ui.keymap.dispatch("prompt.clear", None);
                        ui.keymap.dispatch(&cmd.id, None);
                    } else {
                        ui.toasts.error(format!("/{name} takes no arguments."));
                    }
                    return;
                }
                if !matches!(&*ui.route(),opencode_tui::Route::Session{id} if source.offers_slash(id.as_str(),&name)==Some(false)) {
                    // A pending catalog owns the send until it can check the exact name.
                    ui.keymap.dispatch("prompt.submit", None);
                } else {
                    ui.toasts
                        .error(format!("No command or skill called /{name}."));
                }
            })),
    )
}
