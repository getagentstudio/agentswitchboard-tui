use crate::{
    backend_port::APPROVAL_CALL_BUDGET,
    drive_types::{
        ApprovalListState, ApprovalSlot, DecisionKey, DriveEffect, DriveRejection, PendingDecision,
    },
    session_key::SessionKey,
};
use agentstudio_gateway_contract::{
    local_approval_wire::{
        ApprovalDecideArguments, ApprovalDecideReply, GatewayApprovalAnswer,
        SessionApprovalsArguments, SessionApprovalsReply,
    },
    session_contract::SessionRef,
};
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct Approvals {
    pub slots: BTreeMap<SessionKey, ApprovalSlot>,
    pub pending: BTreeMap<DecisionKey, PendingDecision>,
}

impl Approvals {
    fn slot(&mut self, target: SessionRef) -> &mut ApprovalSlot {
        self.slots
            .entry(SessionKey(target))
            .or_insert_with(|| ApprovalSlot {
                latest_generation: 0,
                state: ApprovalListState::Unknown,
                terminally_decided: Default::default(),
            })
    }
    pub fn detach(&mut self, target: &SessionRef) {
        if let Some(slot) = self.slots.get_mut(&SessionKey(target.clone())) {
            slot.latest_generation += 1;
            slot.state = ApprovalListState::Unknown;
        }
    }

    pub fn refresh(&mut self, target: SessionRef) -> DriveEffect {
        let slot = self.slot(target.clone());
        slot.latest_generation += 1;
        DriveEffect::ListApprovals {
            generation: slot.latest_generation,
            arguments: SessionApprovalsArguments { target },
            budget: APPROVAL_CALL_BUDGET,
        }
    }
    pub fn listed(&mut self, target: SessionRef, generation: u64, reply: SessionApprovalsReply) {
        let Some(slot) = self.slots.get_mut(&SessionKey(target)) else {
            return;
        };
        if generation == 0 || generation != slot.latest_generation {
            return;
        }
        slot.state = match reply {
            SessionApprovalsReply::Unavailable { reason } => {
                let approvals_unreadable_since_ms = match slot.state {
                    ApprovalListState::Unavailable {
                        approvals_unreadable_since_ms,
                        ..
                    } => approvals_unreadable_since_ms,
                    _ => None,
                };
                ApprovalListState::Unavailable {
                    generation,
                    reason,
                    approvals_unreadable_since_ms,
                }
            }
            SessionApprovalsReply::Ready { mut items } => {
                items.retain(|item| !slot.terminally_decided.contains(item.request_id()));
                ApprovalListState::Ready {
                    generation,
                    items: items.into(),
                }
            }
        };
    }

    pub fn submit(
        &mut self,
        key: DecisionKey,
        operation_id: String,
        answer: GatewayApprovalAnswer,
    ) -> DriveEffect {
        if self
            .pending
            .get(&key)
            .is_some_and(|p| p.operation_id != operation_id || p.answer != answer)
            || self
                .slots
                .get(&SessionKey(key.target.clone()))
                .is_some_and(|slot| slot.terminally_decided.contains(&key.request_id))
        {
            return DriveEffect::Rejected(DriveRejection::PendingDecisionConflict {
                target: key.target,
                request_id: key.request_id,
            });
        }
        self.pending
            .entry(key.clone())
            .or_insert_with_key(|key| PendingDecision {
                key: key.clone(),
                operation_id,
                attempt: 0,
                answer,
                in_flight: false,
                last_error: None,
            });
        self.retry(key)
    }
    pub fn retry(&mut self, key: DecisionKey) -> DriveEffect {
        let Some(pending) = self.pending.get_mut(&key) else {
            return DriveEffect::Rejected(DriveRejection::NoPendingDecision {
                target: key.target,
                request_id: key.request_id,
            });
        };
        if pending.in_flight {
            return DriveEffect::Rejected(DriveRejection::DecisionAlreadyInFlight {
                target: key.target,
                request_id: key.request_id,
            });
        }
        pending.attempt += 1;
        pending.in_flight = true;
        pending.last_error = None;
        DriveEffect::DecideApproval {
            attempt: pending.attempt,
            arguments: ApprovalDecideArguments {
                target: key.target,
                request_id: key.request_id,
                operation_id: pending.operation_id.clone(),
                answer: pending.answer.clone(),
            },
            budget: APPROVAL_CALL_BUDGET,
        }
    }

    pub fn finish(
        &mut self,
        key: DecisionKey,
        operation_id: &str,
        attempt: u64,
        reply: ApprovalDecideReply,
    ) {
        let Some(pending) = self.pending.get_mut(&key) else {
            return;
        };
        if !pending.in_flight || pending.attempt != attempt || pending.operation_id != operation_id
        {
            return;
        }
        match reply {
            ApprovalDecideReply::Unavailable { reason } => {
                pending.in_flight = false;
                pending.last_error = Some(reason);
            }
            ApprovalDecideReply::Invalid { .. }
            | ApprovalDecideReply::NotVisible { .. }
            | ApprovalDecideReply::OperationConflict { .. } => {
                // This operation ended. The request may still need a corrected answer.
                self.pending.remove(&key);
            }
            ApprovalDecideReply::SavedDecision {}
            | ApprovalDecideReply::AlreadyDecided { .. }
            | ApprovalDecideReply::TooLate { .. } => {
                self.pending.remove(&key);
                let slot = self.slot(key.target);
                if let ApprovalListState::Ready { items, .. } = &mut slot.state {
                    std::sync::Arc::make_mut(items)
                        .retain(|item| item.request_id() != key.request_id);
                }
                slot.terminally_decided.insert(key.request_id);
            }
        }
    }
}

#[cfg(test)]
#[path = "approval_tracking_test.rs"]
mod tests;
