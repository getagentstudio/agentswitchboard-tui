//! The reader's approval calls over Central's Person-Link (`approvals/R10`, `R51`):
//! `listPersonApprovals`, `readPersonApproval` and `decidePersonApproval`, each a `CallCentral`
//! frame on the same socket as the session list. Central admits the person from the socket, so
//! no call names who answers. Nothing here ever uses the link to the daemon.
//!
//! A decide that is sent again on a new socket after the first one broke carries the same
//! operation id, so Central returns its saved result rather than deciding twice
//! (`approvals/R2`).

use approval_request_protocol::{
    Answer, ApprovalDecideReply, ApprovalListFilter, ApprovalListReply, ApprovalReadReply,
    ApprovalRequestId, CentralSessionId,
};
use central_link_protocol::CentralLinkRpc as _;
use central_link_protocol::person_link_rpc::{
    DecidePersonApproval, DecidePersonApprovalRpc, ListPersonApprovals, ListPersonApprovalsRpc,
    ReadPersonApproval, ReadPersonApprovalRpc,
};
use fleet_rpc::Envelope;
use workspace_ids::RequestId;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};

impl CentralPersonLinkClient {
    /// One page of the requests this person may see, narrowed to `filter` and, when named, to
    /// the requests `session_id` raised; `cursor` is the page's predecessor's `next`.
    pub async fn list_person_approvals(
        &self,
        filter: ApprovalListFilter,
        cursor: Option<ApprovalRequestId>,
        session_id: Option<CentralSessionId>,
    ) -> Result<ApprovalListReply, PersonLinkError> {
        let request = ListPersonApprovalsRpc::request(Envelope {
            target: self.organization().clone(),
            body: ListPersonApprovals {
                limit: Default::default(),
                filter,
                cursor,
                session_id,
            },
        });
        let reply = self.call(request).await?;
        ListPersonApprovalsRpc::take_reply(reply)
            .map(|envelope| envelope.body)
            .ok_or(PersonLinkError::MalformedReply)
    }

    /// The full request this person may see, or `NotVisible`.
    pub async fn read_person_approval(
        &self,
        request_id: ApprovalRequestId,
    ) -> Result<ApprovalReadReply, PersonLinkError> {
        let request = ReadPersonApprovalRpc::request(Envelope {
            target: self.organization().clone(),
            body: ReadPersonApproval { request_id },
        });
        let reply = self.call(request).await?;
        ReadPersonApprovalRpc::take_reply(reply)
            .map(|envelope| *envelope.body)
            .ok_or(PersonLinkError::MalformedReply)
    }

    /// Answers `request_id` as this person, once per `operation_id`.
    pub async fn decide_person_approval(
        &self,
        request_id: ApprovalRequestId,
        operation_id: RequestId,
        answer: Answer,
    ) -> Result<ApprovalDecideReply, PersonLinkError> {
        let request = DecidePersonApprovalRpc::request(Envelope {
            target: self.organization().clone(),
            body: DecidePersonApproval {
                request_id,
                operation_id,
                answer,
            },
        });
        let reply = self.call(request).await?;
        DecidePersonApprovalRpc::take_reply(reply)
            .map(|envelope| envelope.body)
            .ok_or(PersonLinkError::MalformedReply)
    }
}

#[cfg(test)]
#[path = "person_link_approvals_test.rs"]
pub(crate) mod tests;
