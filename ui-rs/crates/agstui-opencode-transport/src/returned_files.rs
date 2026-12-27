//! Take-back grants stay in this window and only on their original session.
use crate::{
    SwitchboardTransport,
    prompt_files::{ReturnedFile, ReturnedFiles, basename},
};
use agentstudio_gateway_contract::{
    session_command_wire::{SessionCommandOutcome, SessionCommandResult},
    session_contract::SessionRef,
};
use std::time::Duration;

impl SwitchboardTransport {
    pub(crate) fn remember_files(&self, target: &SessionRef, result: &SessionCommandResult) {
        if !matches!(result.outcome, SessionCommandOutcome::OnRecord { .. }) {
            return;
        }
        let Some(change) = result
            .router_reply
            .as_ref()
            .and_then(|reply| reply.pointer("/ending/change"))
            .filter(|c| c.get("kind").and_then(|v| v.as_str()) == Some("pulledBack"))
        else {
            return;
        };
        let Some(parts) = change.get("parts").and_then(|v| v.as_array()) else {
            return;
        };
        let mut files = Vec::new();
        for part in parts {
            match part.get("kind").and_then(|v| v.as_str()) {
                Some("text") => continue,
                Some("attachment") => {
                    let Ok(mut file) = serde_json::from_value::<ReturnedFile>(part.clone()) else {
                        return;
                    };
                    let Some(name) = basename(&file.name) else {
                        return;
                    };
                    if !agentstudio_link_core::request_ids::uuid_v7(&file.attachment_id)
                        || files.len() >= 32
                    {
                        return;
                    }
                    file.name = name;
                    files.push(file);
                }
                _ => return,
            }
        }
        if files.is_empty() {
            return;
        }
        // The fixture can return an already expired grant. An explicit
        // deadline can only shorten the normal ten-minute window.
        let now = self.clock.now_unix_ms();
        let until = files
            .iter()
            .filter_map(|f| f.expires_at_ms)
            .fold(now.saturating_add(600_000), u64::min);
        let remaining = until.saturating_sub(now);
        if remaining == 0 {
            files.clear();
        }
        let expiry = self.clock.now().after(Duration::from_millis(remaining));
        let command = result.command_id.clone();
        {
            let mut state = self.lock();
            let stored = &mut state.selection.files.returned;
            if stored.get(target).is_some_and(|old| old.command == command) {
                return;
            }
            stored.insert(
                target.clone(),
                ReturnedFiles {
                    command: command.clone(),
                    files,
                    until,
                },
            );
        }
        self.notify_change();
        if remaining == 0 {
            return;
        }
        let target = target.clone();
        // An abandoned window must not retain its relay for ten minutes.
        let owner = std::sync::Arc::downgrade(&self.screen);
        let wake = std::sync::Arc::downgrade(&self.on_change);
        let clock = self.clock.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                clock.sleep_until(expiry).await;
                let Some(screen) = owner.upgrade() else {
                    return;
                };
                {
                    let mut state = screen
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(old) = state
                        .selection
                        .files
                        .returned
                        .get_mut(&target)
                        .filter(|f| f.command == command)
                    else {
                        return;
                    };
                    old.files.clear();
                    old.until = 0;
                }
                let notify = wake.upgrade().and_then(|wake| {
                    wake.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone()
                });
                if let Some(notify) = notify {
                    notify();
                }
            });
        }
    }
}
