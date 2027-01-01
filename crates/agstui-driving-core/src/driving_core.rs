use std::collections::BTreeMap;

use crate::{
    approval_tracking::Approvals,
    command_tracking::CommandBook,
    drive_types::{
        ApprovalSlot, BodyRangeState, CapabilitiesSlot, CommandKind, DecisionKey, DriveEffect,
        DriveEvent, PendingCreate, PendingDecision, SessionListViewState, TrackedCommand,
    },
    session_key::SessionKey,
    session_state::Sessions,
};
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, SessionApprovalsReply},
    session_commands_ext_wire::SessionCreateReply,
    session_contract::SessionRef,
    session_focus_wire::SessionFocusResult,
};

/// One screen's state. The caller runs effects and feeds completions back to the same core.
#[derive(Default)]
pub struct DrivingCore {
    commands: CommandBook,
    writing: crate::writing_book::WritingBook,
    approvals: Approvals,
    sessions: Sessions,
}

impl DrivingCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn writing(&self) -> &crate::writing_book::WritingBook {
        &self.writing
    }
    pub fn writing_mut(&mut self) -> &mut crate::writing_book::WritingBook {
        &mut self.writing
    }
    pub fn commands(&self) -> &BTreeMap<String, TrackedCommand> {
        &self.commands.commands
    }

    pub fn body_ranges(&self) -> &BTreeMap<String, BodyRangeState> {
        &self.commands.ranges
    }

    pub fn approvals(&self, target: &SessionRef) -> Option<&ApprovalSlot> {
        self.approvals.slots.get(&SessionKey(target.clone()))
    }

    pub fn exhaust_approval_retries(&mut self, target: &SessionRef, now_ms: u64) {
        if let Some(slot) = self.approvals.slots.get_mut(&SessionKey(target.clone()))
            && let crate::ApprovalListState::Unavailable {
                approvals_unreadable_since_ms,
                ..
            } = &mut slot.state
        {
            approvals_unreadable_since_ms.get_or_insert(now_ms);
        }
    }

    pub fn pending_decisions(&self) -> &BTreeMap<DecisionKey, PendingDecision> {
        &self.approvals.pending
    }

    pub fn pending_creates(&self) -> &BTreeMap<String, PendingCreate> {
        &self.sessions.pending
    }

    pub fn create_result(&self, operation_id: &str) -> Option<&SessionCreateReply> {
        self.sessions.completed.get(operation_id)
    }

    pub fn capabilities(&self, target: &SessionRef) -> Option<&CapabilitiesSlot> {
        self.sessions.capabilities.get(&SessionKey(target.clone()))
    }

    pub fn apply_confirmed_title(&mut self, target: &SessionRef, title: &str) {
        if let SessionListViewState::Loaded { sessions, .. } = &mut self.sessions.list {
            for row in sessions.iter_mut().filter(|s| {
                s.session_id == target.session_id && s.endpoint.as_ref() == Some(&target.endpoint)
            }) {
                title.clone_into(&mut row.title);
            }
        }
    }
    pub fn accepted_directory_read(&self, generation: u64) -> bool {
        self.sessions.accepted_directory_read(generation)
    }
    pub fn applied_truncated_catchup(&self, generation: u64) -> bool {
        self.sessions.applied_truncated_catchup(generation)
    }
    pub fn directory_state(&self) -> crate::DirectoryState {
        self.sessions.directory_state()
    }
    pub fn upsert_session(
        &mut self,
        row: agentstudio_gateway_contract::session_list_wire::ListedSession,
    ) {
        self.sessions.upsert(row);
    }

    pub fn session_list(&self) -> &SessionListViewState {
        &self.sessions.list
    }

    /// The session shown by the screen. Gateway acknowledgement is reported separately.
    pub fn active_focus(&self) -> Option<&SessionRef> {
        self.sessions.focus.as_ref()
    }

    pub fn focus_result(&self) -> Option<&Result<SessionFocusResult, String>> {
        self.sessions.focus_result.as_ref()
    }

    pub fn apply(&mut self, event: DriveEvent) -> Vec<DriveEffect> {
        match event {
            DriveEvent::RequestSessionList { arguments, now_ms } => {
                return vec![self.sessions.refresh(arguments, now_ms)];
            }
            DriveEvent::SessionListAnswered { generation, reply } => {
                self.sessions.listed(generation, reply)
            }
            DriveEvent::SessionListTimedOut { generation } => self
                .sessions
                .listed(generation, Err("session list timed out".into())),
            DriveEvent::FocusSession { target } => {
                return self.sessions.switch(target).into_iter().collect();
            }
            DriveEvent::FocusAnswered {
                switch_number,
                result,
            } => self.sessions.focused(switch_number, result),
            DriveEvent::SubmitSessionAction { target, request } => {
                let kind = match request.action_kind() {
                    Some("pullBackQueued") => CommandKind::PullBack,
                    Some("sideChat") => CommandKind::SideChat,
                    Some("closeSideChat") => CommandKind::CloseSideChat,
                    _ => CommandKind::SessionAction,
                };
                return vec![self.commands.submit(
                    request.command_id().to_owned(),
                    request.into_arguments(target),
                    kind,
                    None,
                    None,
                )];
            }
            DriveEvent::SubmitPrompt {
                target,
                request,
                fallback_composer_text,
            } => {
                return vec![self.commands.submit(
                    request.command_id().to_owned(),
                    request.into_arguments(target),
                    CommandKind::Prompt,
                    None,
                    fallback_composer_text,
                )];
            }
            DriveEvent::RequestInterrupt { target, request } => {
                let turn = Some(request.turn_id().to_owned());
                return vec![self.commands.submit(
                    request.command_id().to_owned(),
                    request.into_arguments(target),
                    CommandKind::Interrupt,
                    turn,
                    None,
                )];
            }
            DriveEvent::CommandAnswered {
                target,
                origin,
                result,
            } => self.commands.answer(&target, origin, result),
            DriveEvent::CommandCallFailed {
                target,
                command_id,
                origin,
                cause,
            } => self.commands.fail(&target, &command_id, origin, cause),
            DriveEvent::PollUnknownCommands { target } => return self.commands.poll(&target),
            DriveEvent::RequestBodyRange { arguments } => {
                return vec![self.commands.read(arguments)];
            }
            DriveEvent::BodyRangeAnswered { target, result } => {
                self.commands.finish_read(target, Ok(result))
            }
            DriveEvent::BodyRangeCallFailed {
                target,
                command_id,
                cause,
            } => self.commands.finish_read(target, Err((command_id, cause))),
            DriveEvent::RefreshApprovals { target } => return vec![self.approvals.refresh(target)],
            DriveEvent::ApprovalsAnswered {
                target,
                generation,
                reply,
            } => self.approvals.listed(target, generation, reply),
            DriveEvent::ApprovalsCallFailed {
                target,
                generation,
                cause,
            } => self.approvals.listed(
                target,
                generation,
                SessionApprovalsReply::Unavailable { reason: cause },
            ),
            DriveEvent::SubmitDecision {
                target,
                request_id,
                operation_id,
                answer,
            } => {
                return vec![self.approvals.submit(
                    DecisionKey { target, request_id },
                    operation_id,
                    answer,
                )];
            }
            DriveEvent::RetryPendingDecision { target, request_id } => {
                return vec![self.approvals.retry(DecisionKey { target, request_id })];
            }
            DriveEvent::DecisionAnswered {
                target,
                request_id,
                operation_id,
                attempt,
                reply,
            } => self.approvals.finish(
                DecisionKey { target, request_id },
                &operation_id,
                attempt,
                reply,
            ),
            DriveEvent::DecisionCallFailed {
                target,
                request_id,
                operation_id,
                attempt,
                cause,
            } => self.approvals.finish(
                DecisionKey { target, request_id },
                &operation_id,
                attempt,
                ApprovalDecideReply::Unavailable { reason: cause },
            ),
            DriveEvent::CreateSession { arguments } => {
                return vec![self.sessions.create(arguments)];
            }
            DriveEvent::RetryPendingCreate { operation_id } => {
                return vec![self.sessions.retry(operation_id)];
            }
            DriveEvent::SessionCreateAnswered {
                operation_id,
                attempt,
                reply,
            } => self
                .sessions
                .finish_create(operation_id, attempt, Ok(reply)),
            DriveEvent::SessionCreateCallFailed {
                operation_id,
                attempt,
                cause,
            } => self
                .sessions
                .finish_create(operation_id, attempt, Err(cause)),
            DriveEvent::RequestCapabilities { target } => {
                return vec![self.sessions.request_capabilities(target)];
            }
            DriveEvent::CapabilitiesAnswered {
                target,
                generation,
                reply,
            } => self
                .sessions
                .capabilities_answered(target, generation, reply),
            DriveEvent::CapabilitiesCallFailed {
                target,
                generation,
                cause,
            } => self
                .sessions
                .capabilities_answered(target, generation, Err(cause)),
            DriveEvent::SessionDetached { target } => {
                self.approvals.detach(&target);
                self.sessions.detach(&target);
                self.commands.detach(&target);
            }
        }
        Vec::new()
    }
}
