//! Approvals from Central's Person-Link (`R51`): the waiting list for one session is
//! `listPersonApprovals(waiting, session)` followed by `readPersonApproval` for each item, and an
//! answer is `decidePersonApproval` as the signed-in person. Nothing crosses the link.
//!
//! The screen names a session by its read address on the far Mac; Central's approval calls name
//! it by its Central session id. The two are joined from Central's own session list
//! (`listPersonSessions`), read when a session is first asked about.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayWaitingApproval,
};
use agentstudio_gateway_contract::session_contract::SessionRef;
use approval_request_protocol::{
    ApprovalListFilter, ApprovalListReply, ApprovalReadReply, ApprovalRequestId,
    ApprovalSummaryState, CentralSessionId,
};
use central_link_protocol::person_link_rpc::PersonSessionSummary;
use futures_util::future::BoxFuture;
use workspace_ids::{MachineId, RequestId};

use super::approval_wire_mapping::{central_answer, screen_decide_reply, waiting_approval};
use super::session_approval_source::{
    ApprovalDecision, ApprovalSourceError, SessionApprovalSource,
};
use crate::remote::central_person_link::{CentralPersonLinkClient, PersonLinkError};

/// The most pages of one session's waiting list read for one screen read.
const MAX_WAITING_PAGES: usize = 8;
/// The most pages of Central's session list read to find one session (100 sessions a page).
pub(crate) const MAX_SESSION_PAGES: usize = 50;

/// Central's approvals for the sessions of the far Mac `machine_id`.
pub struct CentralPersonLinkApprovalSource {
    client: Arc<CentralPersonLinkClient>,
    machine_id: MachineId,
    central_sessions: Mutex<HashMap<String, CentralSessionId>>,
}

impl CentralPersonLinkApprovalSource {
    pub fn new(client: Arc<CentralPersonLinkClient>, machine_id: MachineId) -> Self {
        Self {
            client,
            machine_id,
            central_sessions: Mutex::new(HashMap::new()),
        }
    }

    /// Central's id for the session the screen names, from Central's session list, read page
    /// by page until the session is found, the list ends, or `MAX_SESSION_PAGES` pages are read.
    /// A list cut short by that bound is never taken as the session's absence.
    async fn central_session(
        &self,
        session: &SessionRef,
    ) -> Result<CentralSessionId, ApprovalSourceError> {
        if let Some(known) = self.known_session(&session.session_id) {
            return Ok(known);
        }
        let mut after = None;
        for _ in 0..MAX_SESSION_PAGES {
            let page = self
                .client
                .list_person_sessions_after(None, after)
                .await
                .map_err(unavailable)?;
            self.remember_sessions(&page.sessions)?;
            if let Some(found) = self.known_session(&session.session_id) {
                return Ok(found);
            }
            after = page.next;
            if after.is_none() {
                return Err(ApprovalSourceError::Unavailable {
                    reason: "Central does not list this session for you".to_owned(),
                });
            }
        }
        Err(ApprovalSourceError::Unavailable {
            reason: format!(
                "this session is not among the first {MAX_SESSION_PAGES} pages of Central's \
                 session list"
            ),
        })
    }

    /// Keeps the Central id of every listed session on this gateway's far Mac.
    fn remember_sessions(
        &self,
        sessions: &[PersonSessionSummary],
    ) -> Result<(), ApprovalSourceError> {
        let mut known =
            self.central_sessions
                .lock()
                .map_err(|_| ApprovalSourceError::Unavailable {
                    reason: "the session table is unusable".to_owned(),
                })?;
        for summary in sessions {
            if summary.read_address.machine_id == self.machine_id {
                known.insert(
                    summary.read_address.session_id.to_string(),
                    summary.central_session_id.clone(),
                );
            }
        }
        Ok(())
    }

    fn known_session(&self, session_id: &str) -> Option<CentralSessionId> {
        self.central_sessions
            .lock()
            .ok()
            .and_then(|known| known.get(session_id).cloned())
    }

    async fn waiting_for(
        &self,
        session: &SessionRef,
    ) -> Result<Vec<GatewayWaitingApproval>, ApprovalSourceError> {
        let central_session = self.central_session(session).await?;
        let mut waiting_ids = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_WAITING_PAGES {
            let ApprovalListReply::Page { items, next } = self
                .client
                .list_person_approvals(
                    ApprovalListFilter::Waiting,
                    cursor,
                    Some(central_session.clone()),
                )
                .await
                .map_err(unavailable)?;
            waiting_ids.extend(
                items
                    .into_iter()
                    .filter(|summary| matches!(summary.state, ApprovalSummaryState::Waiting {}))
                    .map(|summary| summary.request_id),
            );
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        let mut waiting = Vec::with_capacity(waiting_ids.len());
        for request_id in waiting_ids {
            // A request answered or hidden between the list and its read is no longer waiting.
            match self
                .client
                .read_person_approval(request_id)
                .await
                .map_err(unavailable)?
            {
                ApprovalReadReply::Request { view } => waiting.extend(waiting_approval(&view)),
                ApprovalReadReply::NotVisible {} => {}
            }
        }
        Ok(waiting)
    }

    /// Sends one decision, only for a request the named session raised: Central's decide call
    /// names no session, so this gateway checks the request's own session first. A request that
    /// has already ended is still read, so a replay for the right session reaches Central and
    /// gets its saved result (`approvals/R2`).
    async fn decide(
        &self,
        session: &SessionRef,
        decision: ApprovalDecision,
    ) -> Result<ApprovalDecideReply, ApprovalSourceError> {
        let invalid = |reason: String| Ok(ApprovalDecideReply::Invalid { reason });
        let Ok(request_id) = decision.request_id.parse::<ApprovalRequestId>() else {
            return invalid("the request id is not Central's".to_owned());
        };
        let Ok(operation_id) = decision.operation_id.parse::<RequestId>() else {
            return invalid("the operation id is not a UUIDv7".to_owned());
        };
        let answer = match central_answer(decision.answer) {
            Ok(answer) => answer,
            Err(error) => return invalid(error.to_string()),
        };
        let expected_session = self.central_session(session).await?;
        match self
            .client
            .read_person_approval(request_id.clone())
            .await
            .map_err(unavailable)?
        {
            ApprovalReadReply::Request { view } if view.session_id() == &expected_session => {}
            ApprovalReadReply::Request { .. } => {
                return invalid("this approval belongs to another session".to_owned());
            }
            ApprovalReadReply::NotVisible {} => {
                return invalid("this approval is not visible for this session".to_owned());
            }
        }
        let reply = self
            .client
            .decide_person_approval(request_id, operation_id, answer)
            .await
            .map_err(unavailable)?;
        Ok(screen_decide_reply(&reply))
    }
}

fn unavailable(error: PersonLinkError) -> ApprovalSourceError {
    ApprovalSourceError::Unavailable {
        reason: error.to_string(),
    }
}

impl SessionApprovalSource for CentralPersonLinkApprovalSource {
    fn list_waiting_approvals<'call>(
        &'call self,
        session: &'call SessionRef,
    ) -> BoxFuture<'call, Result<Vec<GatewayWaitingApproval>, ApprovalSourceError>> {
        Box::pin(self.waiting_for(session))
    }

    fn decide_approval<'call>(
        &'call self,
        session: &'call SessionRef,
        decision: ApprovalDecision,
    ) -> BoxFuture<'call, Result<ApprovalDecideReply, ApprovalSourceError>> {
        Box::pin(self.decide(session, decision))
    }
}

#[cfg(test)]
#[path = "central_approval_source_test.rs"]
mod tests;
