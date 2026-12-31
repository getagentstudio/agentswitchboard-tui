//! Serialize directory reads independently of focus and publish only the accepted generation.
use super::{Reply, SwitchboardTransport};
use crate::opencode_route_table::{json_response, refusal};
use agentstudio_gateway_contract::{
    session_contract::SessionRef,
    session_list_wire::{DirectoryRead as Mode, ListedSession},
};
use agstui_driving_core::{DriveEffect, DriveEvent, SessionListViewState, run_with_budget};
use agstui_projection::{AvailabilityEvent, router_reason_words::request_reason};
use serde_json::json;

enum DirectoryRead {
    Initial,
    Recovery,
    Refresh,
}

impl SwitchboardTransport {
    fn directory_mode(&self, ready: Mode) -> Mode {
        use agstui_driving_core::DirectoryState;
        match self.lock().core.directory_state() {
            DirectoryState::Failed
            | DirectoryState::Partial
            | DirectoryState::Stale {
                was_complete: false,
            } => Mode::AwaitInitial,
            DirectoryState::Stale { was_complete: true } => Mode::Catchup,
            DirectoryState::Loading | DirectoryState::Complete => ready,
        }
    }

    pub(crate) async fn sessions(&self) -> Reply {
        self.read_directory(self.directory_mode(Mode::Cached)).await
    }

    pub fn directory_partial(&self) -> bool {
        matches!(
            self.lock().core.directory_state(),
            agstui_driving_core::DirectoryState::Partial
        )
    }

    pub async fn finish_initial_directory(&self) -> bool {
        self.read_directory(Mode::AwaitInitial).await.is_ok()
    }
    pub async fn catchup_sessions(&self) -> bool {
        self.read_directory(self.directory_mode(Mode::Catchup))
            .await
            .is_ok()
    }
    pub(crate) async fn verify_membership(&self) -> bool {
        self.read_directory(Mode::Membership).await.is_ok()
    }

    pub(crate) fn upsert_fork(&self, parent: &SessionRef, id: &str) -> bool {
        let Ok((listed, mut row)) = self.listed(&parent.session_id) else {
            return false;
        };
        let child = SessionRef {
            endpoint: parent.endpoint.clone(),
            session_id: id.into(),
        };
        if &listed != parent || !child.is_valid() || child == *parent {
            return false;
        }
        row.session_id = id.into();
        row.title.clear();
        self.insert_session(row);
        self.can_open_fork(&child)
    }

    pub(crate) fn insert_session(&self, mut row: ListedSession) {
        row.registered_at_ms = Some(self.clock.now_unix_ms());
        row.session_state = Some("active".into());
        self.update_screen(|state| {
            state.core.upsert_session(row);
            state.directory_dirty = true;
        });
    }

    async fn read_directory(&self, mode: Mode) -> Reply {
        let _refresh = self.list_refresh_lock.lock().await;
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
                arguments: agentstudio_gateway_contract::session_list_wire::SessionListArguments {
                    directory_read: Some(mode),
                    ..self.list_arguments()
                },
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
                sessions, partial, ..
            } = state.core.session_list()
            else {
                return Err(refusal(502, "session list unavailable"));
            };
            if !state.core.accepted_directory_read(generation) {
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
