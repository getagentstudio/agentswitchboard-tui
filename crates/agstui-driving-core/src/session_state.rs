use crate::{
    backend_port::{METADATA_CALL_BUDGET, SESSION_LIST_CALL_BUDGET},
    drive_types::{
        CapabilitiesSlot, CapabilitiesState, DriveEffect, DriveRejection, PendingCreate,
        SessionListViewState,
    },
    session_key::SessionKey,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
    },
    session_contract::SessionRef,
    session_focus_wire::{SessionFocusArguments, SessionFocusResult},
    session_list_wire::{ListedSession, SessionListArguments, SessionListReply},
};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryState {
    Loading,
    Partial,
    Complete,
    Stale { was_complete: bool },
    Failed,
}

pub(crate) struct Sessions {
    pending_list: Option<u64>,
    stale: bool,
    read_mode: Option<agentstudio_gateway_contract::session_list_wire::DirectoryRead>,
    changed: Vec<ListedSession>,
    pub list: SessionListViewState,
    list_generation: u64,
    switch_number: u64,
    pub focus: Option<SessionRef>,
    pub focus_result: Option<Result<SessionFocusResult, String>>,
    pub capabilities: BTreeMap<SessionKey, CapabilitiesSlot>,
    pub pending: BTreeMap<String, PendingCreate>,
    pub completed: BTreeMap<String, SessionCreateReply>,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            list: SessionListViewState::Idle,
            pending_list: None,
            stale: false,
            read_mode: None,
            changed: Vec::new(),
            list_generation: 0,
            switch_number: 0,
            focus: None,
            focus_result: None,
            capabilities: BTreeMap::new(),
            pending: BTreeMap::new(),
            completed: BTreeMap::new(),
        }
    }
}

impl Sessions {
    pub fn refresh(&mut self, arguments: SessionListArguments, started_at_ms: u64) -> DriveEffect {
        self.list_generation += 1;
        let generation = self.list_generation;
        self.pending_list = Some(generation);
        self.read_mode = arguments.directory_read;
        self.changed.clear();
        if !matches!(self.list, SessionListViewState::Loaded { .. }) {
            self.list = SessionListViewState::Loading {
                generation,
                started_at_ms,
            };
        }
        DriveEffect::ListSessions {
            generation,
            arguments,
            budget: SESSION_LIST_CALL_BUDGET,
        }
    }

    pub fn listed(&mut self, generation: u64, reply: Result<SessionListReply, String>) {
        if self.pending_list != Some(generation) {
            return;
        }
        self.pending_list = None;
        let mode = self.read_mode.take();
        let had_complete = matches!(
            self.list,
            SessionListViewState::Loaded { partial: false, .. }
        );
        self.stale = (mode.is_some() || !self.changed.is_empty())
            && reply.is_err()
            && matches!(&self.list, SessionListViewState::Loaded { sessions, .. } if !sessions.is_empty());
        if self.stale {
            self.changed.clear();
            return;
        }
        let truncated_warm_catchup = mode
            == Some(agentstudio_gateway_contract::session_list_wire::DirectoryRead::Catchup)
            && had_complete
            && matches!(&reply, Ok(next) if next.partial);
        // The picker validates the generation it painted. An unchanged background
        // reply acknowledges a request without replacing the displayed directory.
        if mode.is_some()
            && self.changed.is_empty()
            && let Ok(next) = &reply
            && let SessionListViewState::Loaded {
                sessions,
                partial,
                workspace_filter_applied,
                ..
            } = &mut self.list
            && *sessions == next.sessions
            && *workspace_filter_applied == next.workspace_filter_applied
        {
            if truncated_warm_catchup {
                self.stale = true;
                *partial = false;
            } else {
                *partial = next.partial;
            }
            return;
        }
        self.list = match reply {
            Ok(SessionListReply {
                sessions,
                partial,
                workspace_filter_applied,
                ..
            }) => {
                if truncated_warm_catchup {
                    self.stale = true;
                }
                SessionListViewState::Loaded {
                    generation,
                    sessions,
                    partial: if truncated_warm_catchup {
                        false
                    } else {
                        partial
                    },
                    workspace_filter_applied,
                }
            }
            Err(message) => SessionListViewState::Error {
                generation,
                message,
            },
        };
        for row in std::mem::take(&mut self.changed) {
            self.upsert(row);
        }
    }

    pub fn accepted_directory_read(&self, generation: u64) -> bool {
        self.list_generation == generation
            && self.pending_list.is_none()
            && !self.stale
            && matches!(self.list, SessionListViewState::Loaded { .. })
    }

    pub fn applied_truncated_catchup(&self, generation: u64) -> bool {
        self.list_generation == generation
            && self.pending_list.is_none()
            && self.stale
            && matches!(
                self.list,
                SessionListViewState::Loaded { partial: false, .. }
            )
    }

    pub fn directory_state(&self) -> DirectoryState {
        match self.list {
            SessionListViewState::Idle | SessionListViewState::Loading { .. } => {
                DirectoryState::Loading
            }
            SessionListViewState::Error { .. } => DirectoryState::Failed,
            SessionListViewState::Loaded { partial, .. } if self.stale => DirectoryState::Stale {
                was_complete: !partial,
            },
            SessionListViewState::Loaded { partial: true, .. } => DirectoryState::Partial,
            SessionListViewState::Loaded { .. } => DirectoryState::Complete,
        }
    }
    pub fn upsert(&mut self, row: ListedSession) {
        if !matches!(self.list, SessionListViewState::Loaded { .. }) {
            self.list = SessionListViewState::Loaded {
                generation: self.list_generation.saturating_sub(1),
                sessions: vec![],
                partial: true,
                workspace_filter_applied: None,
            };
        }
        if let SessionListViewState::Loaded { sessions, .. } = &mut self.list {
            if self.pending_list.is_some() {
                self.changed.push(row.clone());
            }
            if let Some(old) = sessions
                .iter_mut()
                .find(|r| r.machine_id == row.machine_id && r.session_id == row.session_id)
            {
                *old = row;
            } else {
                sessions.insert(0, row);
            }
        }
    }

    pub fn switch(&mut self, target: SessionRef) -> Option<DriveEffect> {
        self.switch_number = self.switch_number.checked_add(1)?;
        self.focus = Some(target.clone());
        self.focus_result = None;
        Some(DriveEffect::FocusSession {
            arguments: SessionFocusArguments {
                target,
                switch_number: self.switch_number,
            },
            budget: METADATA_CALL_BUDGET,
        })
    }

    pub fn focused(&mut self, switch_number: u64, result: Result<SessionFocusResult, String>) {
        if self.focus.is_some()
            && switch_number == self.switch_number
            && self.focus_result.is_none()
        {
            if let Ok(reply) = &result {
                self.switch_number = self.switch_number.max(reply.current_switch_number);
            }
            self.focus_result = Some(result);
        }
    }

    pub fn detach(&mut self, target: &SessionRef) {
        if self.focus.as_ref() == Some(target) {
            self.focus = None;
            self.focus_result = None;
        }
    }

    pub fn request_capabilities(&mut self, target: SessionRef) -> DriveEffect {
        let slot = self
            .capabilities
            .entry(SessionKey(target.clone()))
            .or_insert(CapabilitiesSlot {
                latest_generation: 0,
                state: CapabilitiesState::Unknown,
            });
        slot.latest_generation += 1;
        DriveEffect::SessionCapabilities {
            generation: slot.latest_generation,
            arguments: SessionCapabilitiesArguments { target },
            budget: METADATA_CALL_BUDGET,
        }
    }

    pub fn capabilities_answered(
        &mut self,
        target: SessionRef,
        generation: u64,
        reply: crate::CapabilitiesResult,
    ) {
        let Some(slot) = self.capabilities.get_mut(&SessionKey(target)) else {
            return;
        };
        if generation != slot.latest_generation {
            return;
        }
        slot.state = match reply {
            Ok(capabilities) => CapabilitiesState::Ready {
                generation,
                capabilities,
            },
            Err(reason) => CapabilitiesState::Unavailable { generation, reason },
        };
    }

    pub fn create(&mut self, arguments: SessionCreateArguments) -> DriveEffect {
        let operation_id = arguments.operation_id.clone();
        if self.completed.contains_key(&operation_id)
            || self
                .pending
                .get(&operation_id)
                .is_some_and(|p| p.arguments != arguments)
        {
            return DriveEffect::Rejected(DriveRejection::PendingCreateConflict { operation_id });
        }
        self.pending
            .entry(operation_id.clone())
            .or_insert_with_key(|id| PendingCreate {
                operation_id: id.clone(),
                arguments,
                attempt: 0,
                in_flight: false,
                last_error: None,
            });
        self.retry(operation_id)
    }

    pub fn retry(&mut self, operation_id: String) -> DriveEffect {
        let Some(pending) = self.pending.get_mut(&operation_id) else {
            return DriveEffect::Rejected(DriveRejection::NoPendingCreate { operation_id });
        };
        if pending.in_flight {
            return DriveEffect::Rejected(DriveRejection::CreateAlreadyInFlight { operation_id });
        }
        pending.attempt += 1;
        pending.in_flight = true;
        pending.last_error = None;
        DriveEffect::CreateSession {
            attempt: pending.attempt,
            arguments: pending.arguments.clone(),
            budget: METADATA_CALL_BUDGET,
        }
    }

    pub fn finish_create(
        &mut self,
        operation_id: String,
        attempt: u64,
        reply: Result<SessionCreateReply, String>,
    ) {
        let Some(pending) = self.pending.get_mut(&operation_id) else {
            return;
        };
        if !pending.in_flight || pending.attempt != attempt {
            return;
        }
        match reply {
            Err(cause) => {
                pending.in_flight = false;
                pending.last_error = Some(cause);
            }
            Ok(reply) => {
                self.pending.remove(&operation_id);
                self.completed.insert(operation_id, reply);
            }
        }
    }
}

#[cfg(test)]
#[path = "session_state_test.rs"]
mod tests;
