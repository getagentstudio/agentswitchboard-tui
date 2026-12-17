//! The port the gateway's approval tools read and answer through.

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayWaitingApproval,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use futures_util::future::BoxFuture;

/// Why the waiting list or an answer could not reach Central. It is never an empty list
/// (`approvals/R15`).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalSourceError {
    #[error("approvals are unavailable: {reason}")]
    Unavailable { reason: String },
}

/// One decision as the screen sends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalDecision {
    pub request_id: String,
    /// The screen's operation id; the same id sent again returns the saved result.
    pub operation_id: String,
    pub answer: GatewayApprovalAnswer,
}

/// Where approvals for this gateway's sessions are listed and answered.
pub trait SessionApprovalSource: Send + Sync {
    /// The requests waiting on `session`, each read in full, or why they cannot be read.
    fn list_waiting_approvals<'call>(
        &'call self,
        session: &'call SessionRef,
    ) -> BoxFuture<'call, Result<Vec<GatewayWaitingApproval>, ApprovalSourceError>>;

    /// Sends one decision for a request waiting on `session`.
    fn decide_approval<'call>(
        &'call self,
        session: &'call SessionRef,
        decision: ApprovalDecision,
    ) -> BoxFuture<'call, Result<ApprovalDecideReply, ApprovalSourceError>>;
}
