//! Approval list reads and the evidence required to stop polling early.
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval;
use agstui_driving_core::{ApprovalListState, ApprovalSlot};
use std::sync::Arc;

pub(crate) const REQUEST_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) enum ApprovalRead {
    Follow,
    List,
    Forms,
    Hint,
}

impl ApprovalRead {
    pub(crate) fn keeps_offer_visible(&self, items: &[GatewayWaitingApproval]) -> bool {
        if items.is_empty() {
            return false;
        }
        match self {
            Self::Hint => true,
            Self::Follow => false,
            Self::List | Self::Forms => items
                .iter()
                .all(|item| matches!(item, GatewayWaitingApproval::ProviderQuestion { .. })),
        }
    }
}

pub(crate) enum ApprovalTrigger {
    Refresh,
    Hint(ApprovalBaseline),
}

pub(crate) enum ApprovalBaseline {
    KnownBefore(Arc<Vec<GatewayWaitingApproval>>),
    NotKnown,
}

impl ApprovalBaseline {
    pub(crate) fn at_hint(slot: Option<&ApprovalSlot>, idle: bool) -> Self {
        if idle
            && let Some(slot) = slot
            && !slot.is_refreshing()
            && let ApprovalListState::Ready { items, .. } = &slot.state
        {
            Self::KnownBefore(items.clone())
        } else {
            Self::NotKnown
        }
    }

    pub(crate) fn changed(&self, slot: Option<&ApprovalSlot>) -> bool {
        match self {
            Self::KnownBefore(before) => slot
                .and_then(ApprovalSlot::fresh_items)
                .is_some_and(|now| now != before.as_slice()),
            Self::NotKnown => false,
        }
    }
}

use agentstudio_gateway_contract::local_approval_wire::GatewayApprovalAnswer;
/// Whether the request still offers what the answer picks.
pub(crate) fn answer_offered(
    offer: &GatewayWaitingApproval,
    answer: &GatewayApprovalAnswer,
) -> bool {
    match (offer, answer) {
        (
            GatewayWaitingApproval::ProviderApproval { options, .. }
            | GatewayWaitingApproval::ProviderToolRequest { options, .. },
            GatewayApprovalAnswer::Approval { option_id },
        ) => {
            *option_id != 0
                && options
                    .iter()
                    .filter(|option| option.id == *option_id)
                    .count()
                    == 1
        }
        (
            GatewayWaitingApproval::ProviderQuestion { .. },
            GatewayApprovalAnswer::Question { .. },
        ) => true,
        _ => false,
    }
}
