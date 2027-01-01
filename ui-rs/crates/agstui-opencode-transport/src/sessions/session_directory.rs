//! Serialize directory reads independently of focus and publish only the accepted generation.
use super::{Reply, Screen, SwitchboardTransport};
use crate::opencode_route_table::{json_response, refusal};
use agentstudio_gateway_contract::{
    session_contract::SessionRef,
    session_list_wire::{DirectoryRead as Mode, ListedSession},
};
use agstui_driving_core::{DriveEffect, DriveEvent, SessionListViewState, run_with_budget};
use agstui_projection::{AvailabilityEvent, SanitizedText, router_reason_words::request_reason};
use serde_json::json;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchLookup {
    Found,
    Ambiguous { machines: String },
    OnOtherMachine { requested: String, other: String },
    Missing { scope: String },
}

fn clean_text(raw: &str) -> String {
    SanitizedText::sanitize(raw)
        .as_str()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean_machine_label(raw: &str, machine_id: &str) -> Option<String> {
    let cleaned = clean_text(raw);
    let trimmed = cleaned.strip_suffix(".local").unwrap_or(&cleaned).trim();
    if matches!(
        trimmed,
        "" | "this Mac" | "this-mac" | "another Mac" | "on another Mac"
    ) || trimmed == machine_id
    {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn machine_label_for(state: &Screen, machine_id: &str) -> Option<String> {
    let listed_machine = state
        .selection
        .machines
        .as_ref()
        .and_then(|all| all.iter().find(|m| m.machine_id == machine_id));
    if let Some(label) = listed_machine
        .and_then(|m| m.label.as_deref())
        .and_then(|label| clean_machine_label(label, machine_id))
    {
        return Some(label);
    }
    if let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() {
        for row in sessions.iter().filter(|row| row.machine_id == machine_id) {
            if let Some(label) = row
                .machine_label
                .as_deref()
                .and_then(|label| clean_machine_label(label, machine_id))
            {
                return Some(label);
            }
        }
        if listed_machine.is_none()
            && sessions.iter().any(|row| {
                row.machine_id == machine_id
                    && matches!(row.machine_label.as_deref(), Some("this Mac" | "this-mac"))
            })
        {
            return Some("this Mac".into());
        }
    }
    listed_machine
        .is_some_and(|m| m.this_mac)
        .then(|| "this Mac".into())
}

fn unique_machine_labels<'a>(
    state: &Screen,
    ids: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    let mut seen_ids = Vec::new();
    let mut labels = Vec::new();
    for id in ids {
        if seen_ids.contains(&id) {
            continue;
        }
        seen_ids.push(id);
        let label = machine_label_for(state, id).unwrap_or_else(|| clean_text(id));
        if !label.is_empty() && !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels
}

fn checked_machines_on(state: &Screen, machine: Option<&str>) -> String {
    if let Some(requested) = machine {
        return machine_label_for(state, requested)
            .unwrap_or_else(|| format!("machine {}", clean_text(requested)));
    }
    let from_machines = state
        .selection
        .machines
        .as_deref()
        .filter(|list| !list.is_empty())
        .map(|list| {
            unique_machine_labels(state, list.iter().map(|entry| entry.machine_id.as_str()))
        })
        .unwrap_or_default();
    let labels = if !from_machines.is_empty() {
        from_machines
    } else if let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() {
        unique_machine_labels(state, sessions.iter().map(|row| row.machine_id.as_str()))
    } else {
        Vec::new()
    };
    if labels.is_empty() {
        "your connected Macs".into()
    } else {
        labels.join(", ")
    }
}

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

    pub fn directory_failed(&self) -> bool {
        matches!(
            self.lock().core.directory_state(),
            agstui_driving_core::DirectoryState::Failed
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

    pub fn checked_machines_label(&self, machine: Option<&str>) -> String {
        checked_machines_on(&self.lock(), machine)
    }

    pub fn lookup_launch_session(&self, id: &str, machine: Option<&str>) -> LaunchLookup {
        let state = self.lock();
        let SessionListViewState::Loaded { sessions, .. } = state.core.session_list() else {
            return LaunchLookup::Missing {
                scope: checked_machines_on(&state, machine),
            };
        };
        let matching: Vec<_> = sessions
            .iter()
            .filter(|row| row.session_id == id && machine.is_none_or(|m| row.machine_id == m))
            .collect();
        match matching.as_slice() {
            [_] => LaunchLookup::Found,
            [_, _, ..] => LaunchLookup::Ambiguous {
                machines: unique_machine_labels(
                    &state,
                    matching.iter().map(|row| row.machine_id.as_str()),
                )
                .join(", "),
            },
            [] => {
                if let Some(requested_id) = machine {
                    let other_ids: Vec<_> = sessions
                        .iter()
                        .filter(|row| row.session_id == id && row.machine_id != requested_id)
                        .map(|row| row.machine_id.as_str())
                        .collect();
                    if !other_ids.is_empty() {
                        let other = unique_machine_labels(&state, other_ids).join(", ");
                        return LaunchLookup::OnOtherMachine {
                            requested: checked_machines_on(&state, Some(requested_id)),
                            other,
                        };
                    }
                }
                LaunchLookup::Missing {
                    scope: checked_machines_on(&state, machine),
                }
            }
        }
    }

    pub fn session_list_error(&self) -> Option<String> {
        match self.lock().core.session_list() {
            SessionListViewState::Error { message, .. } => Some(message.clone()),
            _ => None,
        }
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
            let reply_ok = reply.is_ok();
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
            let accepted = state.core.accepted_directory_read(generation);
            let truncated_warm_catchup =
                reply_ok && state.core.applied_truncated_catchup(generation);
            if !accepted && !truncated_warm_catchup {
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
            if !accepted {
                return Err(refusal(409, "incomplete catchup"));
            }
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

#[cfg(test)]
#[path = "session_directory_test.rs"]
mod tests;
