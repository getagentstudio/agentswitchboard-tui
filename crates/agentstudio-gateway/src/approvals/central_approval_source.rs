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
use futures_util::future::BoxFuture;
use workspace_ids::{MachineId, RequestId};

use super::approval_wire_mapping::{central_answer, screen_decide_reply, waiting_approval};
use super::session_approval_source::{
    ApprovalDecision, ApprovalSourceError, SessionApprovalSource,
};
use crate::remote::central_person_link::{CentralPersonLinkClient, PersonLinkError};

/// The most pages of one session's waiting list read for one screen read.
const MAX_WAITING_PAGES: usize = 8;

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

    /// Central's id for the session the screen names, from Central's session list.
    async fn central_session(
        &self,
        session: &SessionRef,
    ) -> Result<CentralSessionId, ApprovalSourceError> {
        if let Some(known) = self.known_session(&session.session_id) {
            return Ok(known);
        }
        let page = self
            .client
            .list_person_sessions(None)
            .await
            .map_err(unavailable)?;
        let mut known =
            self.central_sessions
                .lock()
                .map_err(|_| ApprovalSourceError::Unavailable {
                    reason: "the session table is unusable".to_owned(),
                })?;
        for summary in &page.sessions {
            if summary.read_address.machine_id == self.machine_id {
                known.insert(
                    summary.read_address.session_id.to_string(),
                    summary.central_session_id.clone(),
                );
            }
        }
        known
            .get(&session.session_id)
            .cloned()
            .ok_or_else(|| ApprovalSourceError::Unavailable {
                reason: "Central does not list this session for you".to_owned(),
            })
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

    async fn decide(
        &self,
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
        _session: &'call SessionRef,
        decision: ApprovalDecision,
    ) -> BoxFuture<'call, Result<ApprovalDecideReply, ApprovalSourceError>> {
        Box::pin(self.decide(decision))
    }
}

#[cfg(test)]
#[path = "central_approval_source_test.rs"]
mod tests;
