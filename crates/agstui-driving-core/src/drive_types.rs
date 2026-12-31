use crate::command_request::{ValidatedCommandRequest, ValidatedInterruptRequest};
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Duration;

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply, GatewayApprovalAnswer, GatewayWaitingApproval,
    SessionApprovalsArguments, SessionApprovalsReply,
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandArguments, SessionCommandOutcome,
    SessionCommandResult, SessionCommandStatusArguments,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionCapabilitiesArguments, SessionCreateArguments, SessionCreateReply,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use agentstudio_gateway_contract::session_focus_wire::{SessionFocusArguments, SessionFocusResult};
use agentstudio_gateway_contract::session_list_wire::{
    ListedSession, SessionListArguments, SessionListReply,
};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandKind {
    Prompt,
    PullBack,
    SideChat,
    CloseSideChat,
    SessionAction,
    Interrupt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandReplyOrigin {
    Submit,
    StatusCheck,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandLifecycle {
    /// Emitted to backend; awaiting initial submit answer.
    Submitting,
    /// Gateway answered with one of its wire outcomes (all 14 variants mapped explicitly).
    Wire(SessionCommandOutcome),
    /// Transport error or `COMMAND_CALL_BUDGET` expired before gateway answered.
    /// Pollable via `CheckCommandStatus`; NEVER re-sent (`R42`).
    UncertainTransport { cause: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackedCommand {
    pub target: SessionRef,
    pub command_id: String,
    pub kind: CommandKind,
    pub turn_id: Option<String>,
    pub lifecycle: CommandLifecycle,
    /// Preserved for composer restoration on refused/not-admitted/cancelled/unknown (`R44`).
    pub returned_text: Option<String>,
    /// Preserved verbatim from gateway (including recorded Router refusals inside `OnRecord`!).
    pub router_reply: Option<Value>,
    /// True once `SessionDetached` occurred while this command remained unresolved.
    pub detached_reconciling: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionListViewState {
    Idle,
    Loading {
        generation: u64,
        started_at_ms: u64,
    },
    Loaded {
        generation: u64,
        sessions: Vec<ListedSession>,
        partial: bool,
        workspace_filter_applied: Option<bool>,
    },
    Error {
        generation: u64,
        message: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApprovalListState {
    Unknown,
    Ready {
        generation: u64,
        items: std::sync::Arc<Vec<GatewayWaitingApproval>>,
    },
    /// `approvals/R15`: unreadable list is NEVER collapsed into an empty list!
    Unavailable {
        generation: u64,
        reason: String,
        approvals_unreadable_since_ms: Option<u64>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ApprovalSlot {
    pub latest_generation: u64,
    pub state: ApprovalListState,
    /// Request IDs already terminally decided so a late in-flight list refresh cannot re-show them.
    pub terminally_decided: BTreeSet<String>,
}

impl ApprovalSlot {
    pub fn retries_exhausted(&self) -> bool {
        matches!(
            self.state,
            ApprovalListState::Unavailable {
                approvals_unreadable_since_ms: Some(_),
                ..
            }
        )
    }

    pub fn retry_notice(&self) -> Option<String> {
        let ApprovalListState::Unavailable {
            approvals_unreadable_since_ms: Some(ms),
            ..
        } = self.state
        else {
            return None;
        };
        let minutes = ms / 60_000;
        Some(format!(
            "Can't read approvals since {:02}:{:02}Z · /approvals",
            minutes / 60 % 24,
            minutes % 60
        ))
    }

    pub fn fresh_items(&self) -> Option<&[GatewayWaitingApproval]> {
        match &self.state {
            ApprovalListState::Ready { generation, items }
                if *generation > 0 && *generation == self.latest_generation =>
            {
                Some(items)
            }
            _ => None,
        }
    }

    pub fn is_refreshing(&self) -> bool {
        match &self.state {
            ApprovalListState::Ready { generation, .. }
            | ApprovalListState::Unavailable { generation, .. } => {
                *generation != self.latest_generation
            }
            ApprovalListState::Unknown => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecisionKey {
    pub target: SessionRef,
    pub request_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingDecision {
    pub key: DecisionKey,
    /// Supplied by the caller and preserved across retries.
    pub operation_id: String,
    /// Monotonic attempt counter (1, 2, ...) binding each in-flight call so a late answer
    /// for attempt N cannot clobber attempt N+1.
    pub attempt: u64,
    pub answer: GatewayApprovalAnswer,
    pub in_flight: bool,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingCreate {
    /// Supplied by the caller and preserved across retries.
    pub operation_id: String,
    pub attempt: u64,
    pub arguments: SessionCreateArguments,
    pub in_flight: bool,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CapabilitiesState {
    Unknown,
    Ready {
        generation: u64,
        capabilities:
            Box<agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities>,
    },
    Unavailable {
        generation: u64,
        reason: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilitiesSlot {
    pub latest_generation: u64,
    pub state: CapabilitiesState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BodyRangeState {
    InFlight {
        target: SessionRef,
    },
    Ready {
        target: SessionRef,
        result: SessionCommandResult,
    },
    Failed {
        target: SessionRef,
        cause: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DriveRejection {
    DuplicateCommandId {
        command_id: String,
    },
    DuplicateInFlightInterrupt {
        target: SessionRef,
        turn_id: String,
    },
    DuplicateBodyRangeId {
        command_id: String,
    },
    PendingDecisionConflict {
        target: SessionRef,
        request_id: String,
    },
    DecisionAlreadyInFlight {
        target: SessionRef,
        request_id: String,
    },
    NoPendingDecision {
        target: SessionRef,
        request_id: String,
    },
    PendingCreateConflict {
        operation_id: String,
    },
    CreateAlreadyInFlight {
        operation_id: String,
    },
    NoPendingCreate {
        operation_id: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DriveEffect {
    ListSessions {
        generation: u64,
        arguments: SessionListArguments,
        budget: Duration,
    },
    FocusSession {
        arguments: SessionFocusArguments,
        budget: Duration,
    },
    SubmitCommand {
        arguments: SessionCommandArguments,
        budget: Duration,
    },
    InterruptCommand {
        arguments: SessionCommandArguments,
        budget: Duration,
    },
    CheckCommandStatus {
        arguments: SessionCommandStatusArguments,
        budget: Duration,
    },
    ReadBodyRange {
        arguments: SessionBodyRangeArguments,
        budget: Duration,
    },
    ListApprovals {
        generation: u64,
        arguments: SessionApprovalsArguments,
        budget: Duration,
    },
    DecideApproval {
        attempt: u64,
        arguments: ApprovalDecideArguments,
        budget: Duration,
    },
    CreateSession {
        attempt: u64,
        arguments: SessionCreateArguments,
        budget: Duration,
    },
    SessionCapabilities {
        generation: u64,
        arguments: SessionCapabilitiesArguments,
        budget: Duration,
    },
    Rejected(DriveRejection),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DriveEvent {
    RequestSessionList {
        arguments: SessionListArguments,
        now_ms: u64,
    },
    SessionListAnswered {
        generation: u64,
        reply: Result<SessionListReply, String>,
    },
    SessionListTimedOut {
        generation: u64,
    },
    FocusSession {
        target: SessionRef,
    },
    FocusAnswered {
        switch_number: u64,
        result: Result<SessionFocusResult, String>,
    },
    SubmitSessionAction {
        target: SessionRef,
        request: ValidatedCommandRequest,
    },
    SubmitPrompt {
        target: SessionRef,
        request: ValidatedCommandRequest,
        /// Caller-supplied composer text snapshot held locally for `R44` restoration if
        /// the UI↔gateway transport fails before gateway can echo `returned_text`.
        fallback_composer_text: Option<String>,
    },
    RequestInterrupt {
        target: SessionRef,
        request: ValidatedInterruptRequest,
    },
    CommandAnswered {
        target: SessionRef,
        origin: CommandReplyOrigin,
        result: SessionCommandResult,
    },
    CommandCallFailed {
        target: SessionRef,
        command_id: String,
        origin: CommandReplyOrigin,
        cause: String,
    },
    PollUnknownCommands {
        target: SessionRef,
    },
    RequestBodyRange {
        arguments: SessionBodyRangeArguments,
    },
    BodyRangeAnswered {
        target: SessionRef,
        result: SessionCommandResult,
    },
    BodyRangeCallFailed {
        target: SessionRef,
        command_id: String,
        cause: String,
    },
    RefreshApprovals {
        target: SessionRef,
    },
    ApprovalsAnswered {
        target: SessionRef,
        generation: u64,
        reply: SessionApprovalsReply,
    },
    ApprovalsCallFailed {
        target: SessionRef,
        generation: u64,
        cause: String,
    },
    SubmitDecision {
        target: SessionRef,
        request_id: String,
        operation_id: String,
        answer: GatewayApprovalAnswer,
    },
    RetryPendingDecision {
        target: SessionRef,
        request_id: String,
    },
    DecisionAnswered {
        target: SessionRef,
        request_id: String,
        operation_id: String,
        attempt: u64,
        reply: ApprovalDecideReply,
    },
    DecisionCallFailed {
        target: SessionRef,
        request_id: String,
        operation_id: String,
        attempt: u64,
        cause: String,
    },
    CreateSession {
        arguments: SessionCreateArguments,
    },
    RetryPendingCreate {
        operation_id: String,
    },
    SessionCreateAnswered {
        operation_id: String,
        attempt: u64,
        reply: SessionCreateReply,
    },
    SessionCreateCallFailed {
        operation_id: String,
        attempt: u64,
        cause: String,
    },
    RequestCapabilities {
        target: SessionRef,
    },
    CapabilitiesAnswered {
        target: SessionRef,
        generation: u64,
        reply: crate::CapabilitiesResult,
    },
    CapabilitiesCallFailed {
        target: SessionRef,
        generation: u64,
        cause: String,
    },
    SessionDetached {
        target: SessionRef,
    },
}
