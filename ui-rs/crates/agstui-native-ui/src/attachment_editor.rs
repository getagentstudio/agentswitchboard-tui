//! OpenCode resets the prompt on submit, before its async transport runs.
//! Restore the same in-memory history entry during the send. Clear only
//! that unchanged draft once the Router has recorded the prompt.
use crate::desktop_actions::Refresh;
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use opentui::{app::App, input::KeyEventKind, widget::Widget};
use std::{
    cell::{OnceCell, RefCell},
    rc::{Rc, Weak},
    sync::Arc,
};

pub(super) fn returning_draft(tui: &Tui) -> bool {
    if let Some(draft) = tui.prompt.drafts.take(None) {
        tui.prompt.drafts.save(None, draft);
        return true;
    }
    tui.toasts.current().is_some_and(|notice| {
        matches!(
            notice.title.as_deref(),
            Some(
                "Failed to set up session"
                    | "Creating a session failed"
                    | "Not started"
                    | "Not known yet"
                    | "Not sent"
            )
        )
    })
}
fn draft(tui: &Tui) -> Option<String> {
    tui.textarea.borrow().as_ref().map(|field| field.text())
}
type Saved = Rc<RefCell<Option<(String, String)>>>;
pub(super) struct Editor {
    owner: Rc<OnceCell<Weak<Tui>>>,
    saved: Saved,
}

fn file_chips(area: &opentui::widget::Textarea) -> Vec<(u32, u32)> {
    area.extmarks()
        .iter()
        .filter(|m| m.options.atomic)
        .filter_map(|m| {
            let label = area.buffer().range(m.start, m.end).ok()?;
            let number = label
                .strip_prefix("[Image ")
                .or_else(|| label.strip_prefix("[PDF "))?
                .strip_suffix(']')?;
            number.parse::<u32>().ok()?;
            Some((m.start, m.end))
        })
        .collect()
}
impl Editor {
    pub fn file_chips(&self) -> agstui_switchboard_plugin::FileChips {
        let owner = self.owner.clone();
        let area = move || {
            owner
                .get()
                .and_then(Weak::upgrade)?
                .textarea
                .borrow()
                .clone()
        };
        let shown = area.clone();
        agstui_switchboard_plugin::FileChips::new(
            move || shown().is_some_and(|a| !file_chips(&a).is_empty()),
            move || {
                let Some(area) = area() else {
                    return false;
                };
                let mut chips = file_chips(&area);
                chips.sort_unstable_by_key(|&(start, _)| std::cmp::Reverse(start));
                for &(start, end) in &chips {
                    opencode_tui::prompt::autocomplete::parts::replace(&area, start, end, "");
                }
                !chips.is_empty()
            },
        )
    }

    // Replayed commands and palette selections have no Enter key event.
    // Prepare their rich draft, then let the host command do the send.
    pub(super) fn bind(
        self,
        ui: &Tui,
        source: Arc<SwitchboardTransport>,
    ) -> opentui::keymap::Disposer {
        use opentui::keymap::{Condition, Layer};
        let _ = self.owner.set(ui.weak());
        let window = ui.weak();
        let layer = Layer::new().priority(2).enabled(Condition::when(move || {
            window.upgrade().is_some_and(|ui| {
                matches!(&*ui.route(), Route::Session { .. })
                    && !ui.dialogs.is_open()
                    && ui.keymap.mode() == "base"
            })
        }));
        let window = ui.weak();
        let sends = crate::prompt_delivery::commands(ui, move |_, key| {
            if key.is_none()
                && let Some(ui) = window.upgrade()
            {
                if source.uploading() {
                    return true;
                }
                retain_upload(&ui, &source, &self.saved);
            }
            false
        });
        ui.keymap.keymap().register_layer(layer.commands(sends))
    }
}
fn retain_upload(ui: &Tui, sender: &SwitchboardTransport, held: &Saved) {
    let Some(text) = draft(ui) else {
        return;
    };
    let returned = sender.file_line().is_some();
    if !text.contains("[Image ") && !text.contains("[PDF ") && !returned {
        return;
    }
    let Route::Session { id } = &*ui.route() else {
        return;
    };
    let id = id.as_str().to_owned();
    let restored = sender.hold_for_draft(id.clone());
    let saved = held.clone();
    let window = ui.weak();
    ui.app.defer(move |_| {
        let Some(ui) = window.upgrade() else { return };
        if matches!(&*ui.route(),Route::Session{id:shown} if shown.as_str()==id)
            && draft(&ui).is_some_and(|s| s.is_empty())
        {
            // Literal text resembling a chip is not itself an attachment.
            let Some(entry) = ui
                .prompt
                .history
                .step(&Default::default(), -1, "", Default::default)
            else {
                return;
            };
            if entry.get("text").and_then(|v| v.as_str()) != Some(text.as_str()) {
                return;
            }
            if !returned
                && !entry
                    .get("files")
                    .and_then(|v| v.as_array())
                    .is_some_and(|files| {
                        files.iter().any(|file| {
                            file.get("uri")
                                .and_then(|uri| uri.as_str())
                                .is_some_and(|uri| uri.starts_with("data:"))
                        })
                    })
            {
                return;
            }
            ui.keymap.dispatch("prompt.history.previous", None);
            if draft(&ui).as_ref() == Some(&text) {
                // History navigation places the caret before the first chip.
                if let Some(area) = ui.textarea.borrow().as_ref()
                    && let Ok(end) = area.buffer().byte_index_to_cell_offset(text.len())
                {
                    area.set_cursor_offset(end);
                }
                saved.replace(Some((id, text)));
                restored.send_replace(true);
            }
        }
    });
}
pub(super) fn install(
    app: &App,
    transport: Arc<SwitchboardTransport>,
    handle: agstui_switchboard_plugin::PluginHandle,
) -> Editor {
    let owner = Rc::new(OnceCell::<Weak<Tui>>::new());
    let window = owner.clone();
    let saved = Rc::new(RefCell::new(None::<(String, String)>));
    let held = saved.clone();
    let sender = transport.clone();
    app.on_key_capture(move |cx, key| {
        let Some(ui) = window.get().and_then(Weak::upgrade) else {
            return;
        };
        // The plugin ABI loses repeat information. Keep repeated text for the
        // composer, but stop repeated navigation and confirmation before routing.
        if key.kind == KeyEventKind::Repeat
            && !matches!(key.code, opentui::input::KeyCode::Char(_))
            && (key.matches("escape")
                || matches!(
                    ui.dialogs.key().as_deref(),
                    Some("switchboard.agstui/switchboard.approvals")
                ))
        {
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        if key.kind != KeyEventKind::Press || ui.dialogs.is_open() {
            return;
        }
        if key.matches("enter")
            && ui
                .textarea
                .borrow()
                .as_ref()
                .is_some_and(|area| ui.app.focused().is_some_and(|f| f.is(area)))
        {
            handle.state().clear_prompt_reason();
        }
        if key.matches("escape")
            && let Route::Session { id } = &*ui.route()
            && sender.stop_mode_wait(id.as_str())
        {
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        if key.matches("@")
            && let Route::Session { id } = &*ui.route()
            && let Some(message) = sender.send_block(id.as_str())
        {
            crate::toast_notices::show_error(&ui, message);
        }
        if key.matches("escape") && handle.state().end_prompt_wait(None) {
            if draft(&ui).is_some_and(|text| text.contains("[Image ") || text.contains("[PDF "))
                || sender.file_line().is_some()
            {
                use opencode_tui_ui::toast::{ToastOptions, Variant};
                crate::toast_notices::show_with_options(
                    &ui,
                    ToastOptions::new(Variant::Info, agstui_opencode_transport::UPLOAD_CANCELLED)
                        .title("Cancelled"),
                );
            }
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        if (key.matches("escape") || key.matches("ctrl+c")) && sender.cancel_upload() {
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        if ui.keymap.mode() != "base" {
            return;
        }
        if matches!(&*ui.route(), Route::Home) {
            // Clear resets the editor programmatically, without an on_change
            // event. Check before input and after edits. Enter also empties
            // the field, but its draft still belongs to the pending send.
            if sender.has_home_retry()
                && let Some(area) = ui.textarea.borrow().as_ref()
            {
                if area.text().is_empty() {
                    sender.abandon_home_draft();
                } else if !key.matches("enter") {
                    let id = area.id();
                    let window = ui.weak();
                    let transport = sender.clone();
                    cx.app().defer(move |_| {
                        if let Some(ui) = window.upgrade()
                            && matches!(&*ui.route(), Route::Home)
                            && ui
                                .textarea
                                .borrow()
                                .as_ref()
                                .is_some_and(|a| a.id() == id && a.text().is_empty())
                        {
                            transport.abandon_home_draft();
                        }
                    });
                }
            }
            return;
        }
        if !key.matches("enter") {
            return;
        }
        if matches!(&*ui.route(), Route::Session {id} if sender.send_block(id.as_str()).is_some()) {
            return;
        }
        if sender.uploading() {
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        retain_upload(&ui, &sender, &held);
    });
    let editor = Editor {
        owner: owner.clone(),
        saved: saved.clone(),
    };
    let window = owner;
    app.on_message(move |_, _: &Refresh| {
        let Some((session, accepted)) = transport.take_upload_result() else {
            return;
        };
        let Some((id, text)) = saved.take() else {
            return;
        };
        let Some(ui) = window.get().and_then(Weak::upgrade) else {
            return;
        };
        if accepted
            && id == session
            && matches!(&*ui.route(),Route::Session{id:shown} if shown.as_str()==id)
            && draft(&ui).as_ref() == Some(&text)
        {
            ui.keymap.dispatch("prompt.clear", None);
        }
    });
    editor
}

// OpenCode tracks attachments by atomic cell ranges. Edit from right to
// left so only the PDF marks disappear and all other ranges move normally.
fn replace_pdf_chips(
    area: &opentui::widget::Textarea,
    mut replacements: Vec<(u32, u32, &str, &str)>,
) {
    replacements.sort_unstable_by_key(|(start, ..)| std::cmp::Reverse(*start));
    for (start, end, label, path) in replacements {
        if area
            .extmarks()
            .iter()
            .any(|mark| mark.options.atomic && mark.start == start && mark.end == end)
            && area
                .buffer()
                .range(start, end)
                .is_ok_and(|value| value == label)
        {
            opencode_tui::prompt::autocomplete::parts::replace(area, start, end, path);
        }
    }
}

// A refusal must consume the paste before OpenCode adds an atomic chip.
pub(super) fn paste_attachment(
    source: &SwitchboardTransport,
    host: &dyn opencode_plugin::abi::Host,
    text: &str,
) -> opencode_plugin::abi::interact::Handled {
    use opencode_plugin::abi::{ComposerEdit, Route as HostRoute, interact::Handled};
    let route = host.route();
    let session = match &route {
        HostRoute::Session { id } => Some(id.as_str()),
        HostRoute::Home => None,
        HostRoute::Plugin { .. } => return Handled::Pass,
    };
    let model = host.model();
    let provider = model.as_ref().map(|m| m.provider_id.as_str());
    let text = text.trim();
    let refusal = if let Some(data) = text.strip_prefix("data:") {
        let Some((media, encoded)) = data.split_once(";base64,") else {
            return Handled::Pass;
        };
        if !media.starts_with("image/") && media != "application/pdf" {
            return Handled::Pass;
        }
        source.pasted_data_refusal(session, provider, media, encoded)
    } else {
        let path = opencode_tui::prompt::attach::normalize_pasted_filepath(text, cfg!(windows));
        let path = std::path::Path::new(&path);
        let Some(extension) = path.extension().and_then(|s| s.to_str()) else {
            return Handled::Pass;
        };
        let media = match extension.to_ascii_lowercase().as_str() {
            "pdf" => "application/pdf",
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "avif" => "image/avif",
            _ => return Handled::Pass,
        };
        let Some(size) = path
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
        else {
            return Handled::Pass;
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("attachment");
        let refusal = source.pasted_file_refusal(session, provider, name, media, size);
        if refusal.is_some()
            && media == "application/pdf"
            && source.can_insert_pdf_path(session, size)
            && let Ok(absolute) = std::path::absolute(path)
            && let Some(path) = absolute.to_str()
        {
            host.edit_composer(ComposerEdit::Insert {
                text: format!("{path} "),
            });
        }
        refusal
    };
    if let Some(message) = refusal {
        crate::toast_notices::show_plugin_info(host, message);
        Handled::Consume
    } else {
        Handled::Pass
    }
}

pub(super) fn file_refused(ui: &Tui, source: &SwitchboardTransport) -> bool {
    if !source.take_file_refusal() {
        return false;
    }
    let route = ui.route();
    let session = match &*route {
        Route::Session { id } => Some(id.as_str()),
        Route::Home => None,
        Route::Plugin { .. } => return true,
    };
    if !source.take_local_pdf_retry(session) {
        return true;
    }
    let Some(entry) = ui
        .prompt
        .history
        .step(&Default::default(), -1, "", Default::default)
    else {
        return true;
    };
    let window = ui.weak();
    ui.app.defer(move |_| {
        let Some(ui) = window.upgrade().filter(|ui| *ui.route() == *route) else {
            return;
        };
        if entry.get("text").and_then(|text| text.as_str()) != draft(&ui).as_deref() {
            return;
        }
        if let Some(area) = ui.textarea.borrow().clone()
            && let Some(files) = entry.get("files").and_then(|files| files.as_array())
        {
            let replacements = files.iter().filter_map(|file| {
                let path = file.get("path")?.as_str()?;
                let uri = file.get("uri")?.as_str()?;
                if !uri.starts_with("data:application/pdf;")
                    || !std::path::Path::new(path).is_absolute()
                {
                    return None;
                }
                let mention = file.get("mention")?;
                let start = u32::try_from(mention.get("start")?.as_u64()?).ok()?;
                let end = u32::try_from(mention.get("end")?.as_u64()?).ok()?;
                Some((start, end, mention.get("text")?.as_str()?, path))
            });
            replace_pdf_chips(&area, replacements.collect());
        }
    });
    true
}
