//! Translate host submission failures without losing the draft or the reason.
use agstui_opencode_transport::SwitchboardTransport;
use opencode_tui::{Route, Tui};
use std::sync::Arc;

fn unmapped_status(message: &str) -> bool {
    let message = message.trim();
    let code = message
        .rsplit_once("UnexpectedStatus: ")
        .map(|(_, code)| code)
        .unwrap_or(message);
    message.contains("UnexpectedStatus: ")
        || message.starts_with('{')
        || matches!(code.parse::<u16>(), Ok(400..=599))
        || message
            .split_once("declared error ")
            .is_some_and(|(_, code)| code.starts_with(|c: char| c.is_ascii_digit()))
}

pub(super) fn install(tui: &Tui, transport: Arc<SwitchboardTransport>) {
    // The store can remove an optimistic tab before OpenCode's submit
    // failure saves its draft. In that order Home is already mounted.
    let files = transport;
    let home = tui.weak();
    tui.app.on_layout_changed(move |cx, _, _| {
        let Some(tui) = home.upgrade() else { return };
        let Some(mut notice) = tui.toasts.current() else {
            return;
        };
        let creation_failed = notice.title.as_deref() == Some("Creating a session failed");
        let failed_start =
            creation_failed || notice.title.as_deref() == Some("Failed to set up session");
        let send_failed = notice.title.as_deref() == Some("Failed to send prompt");
        let failed_prompt = failed_start || send_failed;
        let file_refused = failed_prompt && crate::attachment_editor::file_refused(&tui, &files);
        let lifetime = std::time::Duration::from_secs(12);
        let raw_error = unmapped_status(&notice.message);
        if raw_error
            || send_failed
            || creation_failed
            || file_refused
            || notice.duration != Some(lifetime)
        {
            if raw_error {
                notice.message = agstui_opencode_transport::request_reason(&notice.message);
            }
            if let Some(reason) =
                crate::selection_recovery::restore_refused(&tui, &files, &notice.message)
            {
                notice.title = Some("Not changed".into());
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
            // Replace the host default once. Pausing queues all subsequent
            // notices behind this one, including replacement-turn warnings.
            tui.toasts.show(notice.duration(lifetime));
        }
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
