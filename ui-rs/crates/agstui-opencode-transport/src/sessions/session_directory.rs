//! Serialize directory reads with focus changes and publish only the accepted generation.
use super::{Reply, SwitchboardTransport};
use crate::opencode_route_table::{json_response, refusal};
use agstui_driving_core::{DriveEffect, DriveEvent, SessionListViewState, run_with_budget};
use agstui_projection::{AvailabilityEvent, router_reason_words::request_reason};
use serde_json::json;

enum DirectoryRead {
    Initial,
    Recovery,
    Refresh,
}

impl SwitchboardTransport {
    pub(crate) async fn sessions(&self) -> Reply {
        let _refresh = self.session_navigation.lock().await;
        let read = match self.lock().core.session_list() {
            SessionListViewState::Idle => DirectoryRead::Initial,
            SessionListViewState::Error { .. } | SessionListViewState::Loading { .. } => {
                DirectoryRead::Recovery
            }
            SessionListViewState::Loaded { .. } => DirectoryRead::Refresh,
        };
        let Some(DriveEffect::ListSessions {
            generation,
            arguments,
            budget,
        }) = self
            .lock()
            .core
            .apply(DriveEvent::RequestSessionList {
                arguments: self.list_arguments(),
                now_ms: self.clock.now_unix_ms(),
            })
            .pop()
        else {
            return Err(refusal(409, "list rejected"));
        };
        let reply = run_with_budget(
            self.clock.as_ref(),
            budget,
            self.backend.list_sessions(arguments),
        )
        .await
        .map(crate::client_selection::with_machine_labels);
        let response = self.update_screen(|state| {
            let directory = reply
                .as_ref()
                .ok()
                .map(|list| (list.machines.clone(), list.workspaces.clone()));
            let mut reply = reply;
            if let Ok(list) = &mut reply {
                self.name_list(state, &mut list.sessions);
            }
            state.core.apply(DriveEvent::SessionListAnswered {
                generation,
                reply: reply.map_err(|e| request_reason(&e.to_string())),
            });
            let SessionListViewState::Loaded {
                sessions,
                partial,
                generation: current,
                ..
            } = state.core.session_list()
            else {
                return Err(refusal(502, "session list unavailable"));
            };
            if *current != generation {
                return Err(refusal(409, "superseded list"));
            }
            if !matches!(read, DirectoryRead::Refresh) {
                state.selection.home = None;
                state.selection.home_notice = None;
            }
            if let Some((machines, workspaces)) = directory {
                state.selection.machines = machines;
                state.selection.workspaces = workspaces;
            }
            let rows: Vec<_> = sessions.iter().map(|s| state.listed_info(s)).collect();
            for target in crate::session_catalog::archived_targets(sessions) {
                state
                    .chats
                    .entry(target)
                    .or_default()
                    .change(AvailabilityEvent::Archived);
            }
            state.directory_dirty = true;
            self.emit("switchboard.sessions.updated", json!({"sessions":rows}));
            Ok(json_response(
                200,
                json!({"data":rows,"cursor":{},"partial":partial}),
            ))
        });
        // A pre-mount first read has no Home catalog. Keep its initial event stream
        // free of unrelated catalog updates. A mounted shell binds on_change.
        let invalidate = match read {
            DirectoryRead::Initial => self
                .on_change
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some(),
            DirectoryRead::Recovery => true,
            DirectoryRead::Refresh => false,
        };
        if invalidate && response.is_ok() {
            self.invalidate_lists();
        }
        response
    }
}
