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

impl Editor {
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
        if key.kind != KeyEventKind::Press {
            return;
        }
        let Some(ui) = window.get().and_then(Weak::upgrade) else {
            return;
        };
        if ui.dialogs.is_open() {
            return;
        }
        if key.matches("escape") && handle.state().end_prompt_wait(None) {
            if draft(&ui).is_some_and(|text| text.contains("[Image ") || text.contains("[PDF "))
                || sender.file_line().is_some()
            {
                ui.toasts.error(agstui_opencode_transport::UPLOAD_CANCELLED);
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
        if key.matches("f4") && sender.file_line().is_some() && !sender.uploading() {
            sender.clear_returned_files();
            cx.prevent_default();
            cx.stop_propagation();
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
