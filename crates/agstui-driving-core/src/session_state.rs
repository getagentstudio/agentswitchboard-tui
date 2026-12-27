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
        SessionCapabilitiesArguments, SessionCapabilitiesReply, SessionCreateArguments,
        SessionCreateReply,
    },
    session_contract::SessionRef,
    session_focus_wire::{SessionFocusArguments, SessionFocusResult},
    session_list_wire::{SessionListArguments, SessionListReply},
};
use std::collections::BTreeMap;

pub(crate) struct Sessions {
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
        self.list = SessionListViewState::Loading {
            generation,
            started_at_ms,
        };
        DriveEffect::ListSessions {
            generation,
            arguments,
            budget: SESSION_LIST_CALL_BUDGET,
        }
    }

    pub fn listed(&mut self, generation: u64, reply: Result<SessionListReply, String>) {
        if !matches!(self.list, SessionListViewState::Loading { generation: current, .. } if current == generation)
        {
            return;
        }
        self.list = match reply {
            Ok(SessionListReply {
                sessions,
                partial,
                workspace_filter_applied,
                ..
            }) => SessionListViewState::Loaded {
                generation,
                sessions,
                partial,
                workspace_filter_applied,
            },
            Err(message) => SessionListViewState::Error {
                generation,
                message,
            },
        };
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
        reply: SessionCapabilitiesReply,
    ) {
        let Some(slot) = self.capabilities.get_mut(&SessionKey(target)) else {
            return;
        };
        if generation != slot.latest_generation {
            return;
        }
        slot.state = match reply {
            SessionCapabilitiesReply::Ready { capabilities } => CapabilitiesState::Ready {
                generation,
                capabilities,
            },
            SessionCapabilitiesReply::Unavailable { reason } => {
                CapabilitiesState::Unavailable { generation, reason }
            }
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
