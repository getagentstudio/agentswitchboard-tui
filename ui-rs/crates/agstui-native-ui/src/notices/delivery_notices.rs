//! Translate host submission failures without losing the draft or the reason.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};

fn draft_failure_reason(title: Option<&str>, message: &str) -> Option<String> {
    matches!(
        title,
        Some("Creating a session failed" | "Failed to set up session" | "Failed to send prompt")
    )
    .then(|| agstui_opencode_transport::request_reason(message))
}

pub(super) fn install(tui: &Tui, hold: super::Hold) {
    // The store can remove an optimistic tab before OpenCode's submit
    // failure saves its draft. In that order Home is already mounted.
    let files = hold.source.clone();
    let home = tui.weak();
    let mut first_prompt = None;
    tui.app.on_layout_changed(move |cx, _, _| {
        let Some(tui) = home.upgrade() else { return };
        if let Route::Session { id } = &*tui.route() {
            if files.is_starting(id.as_str()) || tui.data.read(|s| s.is_creating(id)) {
                if first_prompt.is_none() {
                    first_prompt =
                        tui.prompt
                            .history
                            .step(&Default::default(), -1, "", Default::default);
                }
            } else if !files.failed_start(id.as_str())
                && !crate::attachment_editor::returning_draft(&tui)
            {
                first_prompt = None;
            }
        }
        let Some(mut notice) = tui.toasts.current() else {
            return;
        };
        if notice.message == "Native platform clipboard operation failed" {
            notice.message =
                "Couldn’t read the clipboard. Copy the text or image and try again.".into();
            crate::toast_notices::show_with_options(&tui, notice);
            return;
        }
        let lifetime = std::time::Duration::from_secs(12);
        if notice.duration == Some(lifetime) {
            return;
        }
        let Some(reason) = draft_failure_reason(notice.title.as_deref(), &notice.message) else {
            return;
        };
        notice.message = reason;
        let creation_failed = notice.title.as_deref() == Some("Creating a session failed");
        let failed_start =
            creation_failed || notice.title.as_deref() == Some("Failed to set up session");
        if failed_start && let Some(prompt) = first_prompt.take() {
            let home_draft = tui.prompt.drafts.take(None);
            let current = home_draft
                .as_ref()
                .and_then(|d| d.prompt.get("text")?.as_str())
                .map(str::to_owned)
                .or_else(|| {
                    matches!(&*tui.route(), Route::Home)
                        .then(|| tui.textarea.borrow().as_ref().map(|a| a.text()))
                        .flatten()
                });
            if let Some(draft) = home_draft {
                tui.prompt.drafts.save(None, draft);
            }
            if current.is_some_and(|text| {
                !text.is_empty() && prompt.get("text").and_then(|v| v.as_str()) != Some(&text)
            }) {
                files.park_editor(
                    agstui_driving_core::writing_book::Destination::Home,
                    agstui_driving_core::writing_book::EditorDraft {
                        prompt,
                        cursor: u32::MAX,
                    },
                );
            }
        }
        let send_failed = notice.title.as_deref() == Some("Failed to send prompt");
        let file_refused = crate::attachment_editor::file_refused(&tui, &files);
        let mut returning_reason = None;
        let restored = crate::selection_recovery::restore_refused(&tui, &files, &notice.message);
        // A fast refusal can remove the provisional session before Home
        // ever unmounts. Reset before publishing the refusal and draft.
        if failed_start && restored.is_none() && matches!(*tui.route(), Route::Home) {
            super::home_program::reset_start_mode(&tui, &hold);
        }
        if let Some(reason) = restored {
            notice.title = Some(
                if reason == "Stopped waiting. Your prompt was not sent."
                    || reason.starts_with("The mode is now ")
                    || files.mode_wait_line().is_some()
                {
                    "Not sent"
                } else {
                    "Not changed"
                }
                .into(),
            );
            notice.message = reason;
        } else if notice.message == agstui_opencode_transport::UPLOAD_CANCELLED {
            notice.variant = Default::default();
            notice.title = Some("Cancelled".into());
        } else if notice.message == agstui_opencode_transport::UNKNOWN_OUTCOME {
            notice.title = Some("Not known yet".into());
        } else if send_failed
            || file_refused
            || (failed_start && notice.message == SwitchboardTransport::returned_start_notice())
        {
            notice.title = Some("Not sent".into());
        } else if creation_failed {
            let title = if notice.message.contains("The session may have been started") {
                "Not known yet"
            } else {
                "Not started"
            };
            notice.title = Some(title.into());
        }
        if files
            .prompt_loss_reason(match &*tui.route() {
                Route::Session { id } => Some(id.as_str()),
                _ => None,
            })
            .is_none()
            && notice.title.as_deref() != Some("Cancelled")
        {
            crate::prompt_reason::remember(&tui, &notice.message);
            if failed_start {
                returning_reason = Some(notice.message.clone());
            }
        }
        crate::toast_notices::show_with_options(&tui, notice.duration(lifetime));
        if !matches!(&*tui.route(), Route::Home) && !failed_start {
            return;
        }
        let window = tui.weak();
        cx.app().defer(move |_| {
            let Some(tui) = window.upgrade() else { return };
            let empty = tui
                .textarea
                .borrow()
                .as_ref()
                .is_some_and(|area| area.text().is_empty());
            if empty
                && (matches!(&*tui.route(), Route::Home) || failed_start)
                && let Some(draft) = tui.prompt.drafts.take(None)
            {
                // If Home mounted before the failure, remember saw an empty
                // editor. The reason belongs to the draft being restored.
                if let Some(reason) = returning_reason
                    && let Some(text) = draft.prompt.get("text").and_then(|v| v.as_str())
                    && let Some(handle) = agstui_switchboard_plugin::PluginHandle::for_window()
                {
                    handle.state().explain_prompt(None, text, &reason);
                }
                // Remount through the public route so OpenCode restores the
                // full entry, including its cursor and mention metadata.
                tui.prompt.drafts.save(None, draft);
                tui.navigate(Route::Home);
            }
        });
    });
}

#[cfg(test)]
#[path = "delivery_notices_test.rs"]
mod tests;
