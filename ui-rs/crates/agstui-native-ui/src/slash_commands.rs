//! Native autocomplete owns selection. Resolve exact typed names in base mode.
use opencode_tui::Tui;
use opentui::keymap::{Binding, Condition, Disposer, Layer};

pub(super) fn slash_name(text: &str) -> Option<&str> {
    let name = text.strip_prefix('/')?.split(char::is_whitespace).next()?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

fn typed(tui: &Tui) -> Option<String> {
    if tui.dialogs.is_open() || tui.keymap.mode() != "base" {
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

pub(super) fn home_refusal(ui: &Tui, text: &str) -> Option<String> {
    let name = slash_name(text)?;
    if matches!(name, "usage" | "btw") {
        return Some(format!("Open a chat first, then use /{name}."));
    }
    crate::command_access::reserved_at_home(ui, name)
        .then(|| format!("No command or skill called /{name}."))
}

pub(super) fn bind(
    tui: &Tui,
    source: std::sync::Arc<agstui_opencode_transport::SwitchboardTransport>,
) -> Disposer {
    bind_popup_tap(tui);
    let weak = tui.weak();
    let submit = tui.weak();
    tui.keymap.keymap().register_layer(
        Layer::new()
            // Resolve typed names before catalog, mode and stop holds capture Enter.
            .priority(9)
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
                if !bare && let opencode_tui::Route::Session {id} = &*ui.route()
                    && let Some(reason) = source.send_block(id.as_str()) {
                    crate::prompt_reason::refuse(&ui, reason);
                    return;
                }
                if name == "account" && !crate::account_switch_dialog::available(&ui, &source) {
                    crate::prompt_reason::refuse(&ui,"Account switching is unavailable for this chat or Router version.");
                    return;
                }
                if name == "remove-attachments" {
                    remove_files(&ui, &text);
                    return;
                }
                if name.is_empty() {
                    crate::host_commands::dispatch(&ui, "prompt.submit");
                    return;
                }
                if let Some(cmd) = ui.keymap.commands().into_iter().find(|cmd| {
                    cmd.slash
                        .as_ref()
                        .is_some_and(|s| s.name == name || s.aliases.contains(&name))
                }) {
                    if cmd.slash.is_some_and(|s| s.arguments) {
                        crate::host_commands::dispatch(&ui, "prompt.submit");
                    } else if bare {
                        ui.keymap.dispatch("prompt.clear", None);
                        crate::host_commands::dispatch(&ui, &cmd.id);
                    } else {
                        crate::prompt_reason::refuse(&ui,format!("/{name} takes no arguments."));
                    }
                    return;
                }
                if matches!(&*ui.route(), opencode_tui::Route::Home)
                    && let Some(reason) = home_refusal(&ui, &text)
                {
                    crate::prompt_reason::refuse(&ui,reason);
                    return;
                }
                if !matches!(&*ui.route(),opencode_tui::Route::Session{id} if source.offers_slash(id.as_str(),&name)==Some(false)) {
                    // A pending catalog owns the send until it can check the exact name.
                    crate::host_commands::dispatch(&ui, "prompt.submit");
                } else {
                    crate::prompt_reason::refuse(&ui,format!("No command or skill called /{name}."));
                }
            })),
    )
}

fn remove_files(ui: &Tui, text: &str) {
    if let Some(area) = ui.textarea.borrow().clone() {
        let prefix =
            "/remove-attachments".len() + usize::from(text.starts_with("/remove-attachments "));
        if let Ok(end) = area.buffer().byte_index_to_cell_offset(prefix) {
            opencode_tui::prompt::autocomplete::parts::replace(&area, 0, end, "");
        }
    }
    crate::host_commands::dispatch(ui, "switchboard.remove_files");
}

// Changing selection rebuilds the rows on Down. A detached row cannot receive Up.
// Only finish a matching press on a pointer row above this slash composer.
fn bind_popup_tap(tui: &Tui) {
    use opentui::{
        input::{MouseButton, MouseEventKind},
        prelude::MousePointer,
        widget::Widget,
    };
    use std::{cell::Cell, rc::Rc};
    let pressed = Rc::new(Cell::new(None));
    let down = pressed.clone();
    let owner = tui.weak();
    let mut bound = None;
    tui.app.on_layout_changed(move |_, _, _| {
        let Some(ui) = owner.upgrade() else { return };
        let Some(area) = ui.textarea.borrow().clone() else {
            return;
        };
        // OpenCode mounts the popup as a sibling of the editor frame on the
        // prompt root. Its rows alone bubble pointer events above that root.
        let Some(root) = area
            .parent()
            .and_then(|body| body.parent())
            .and_then(|frame| frame.parent())
        else {
            return;
        };
        if bound == Some(root.id()) {
            return;
        }
        bound = Some(root.id());
        let anchor = root.downgrade();
        let selected = down.clone();
        let window = ui.weak();
        root.on_mouse(move |cx, event| {
            if event.kind != MouseEventKind::Down(MouseButton::Left) {
                return;
            }
            selected.set(None);
            let (Some(ui), Some(root)) = (window.upgrade(), anchor.upgrade()) else {
                return;
            };
            if ui.keymap.mode() == "autocomplete"
                && !ui.dialogs.is_open()
                && cx.app().mouse_pointer() == MousePointer::POINTER
                && f64::from(event.y) < root.rect().screen_y
                && ui
                    .textarea
                    .borrow()
                    .as_ref()
                    .is_some_and(|a| a.text().starts_with('/'))
            {
                selected.set(Some((event.x, event.y)));
            }
        });
    });
    let owner = tui.weak();
    tui.app.on_mouse(move |_, event| match event.kind {
        MouseEventKind::Up(MouseButton::Left) => {
            if pressed.take() == Some((event.x, event.y))
                && let Some(ui) = owner.upgrade()
                && ui.keymap.mode() == "autocomplete"
                && !ui.dialogs.is_open()
            {
                ui.keymap.dispatch("prompt.autocomplete.select", None);
            }
        }
        MouseEventKind::Drag(_) => pressed.set(None),
        _ => {}
    });
}
