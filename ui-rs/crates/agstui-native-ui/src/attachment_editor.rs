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
            Some("Failed to set up session" | "Creating a session failed" | "Not sent")
        )
    })
}
fn draft(tui: &Tui) -> Option<String> {
    tui.textarea.borrow().as_ref().map(|field| field.text())
}
pub(super) fn install(app: &App, transport: Arc<SwitchboardTransport>) -> Rc<OnceCell<Weak<Tui>>> {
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
        if (key.matches("escape") || key.matches("ctrl+c")) && sender.cancel_upload() {
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        if ui.dialogs.is_open() || ui.keymap.mode() != "base" {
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
        if sender.uploading() {
            cx.prevent_default();
            cx.stop_propagation();
            return;
        }
        let Some(text) = draft(&ui) else {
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
        cx.app().defer(move |_| {
            let Some(ui) = window.upgrade() else { return };
            if matches!(&*ui.route(),Route::Session{id:shown} if shown.as_str()==id)
                && draft(&ui).is_some_and(|s| s.is_empty())
            {
                // Literal text resembling a chip is not itself an attachment.
                let Some(entry) =
                    ui.prompt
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
    });
    let window = owner.clone();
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
    owner
}
