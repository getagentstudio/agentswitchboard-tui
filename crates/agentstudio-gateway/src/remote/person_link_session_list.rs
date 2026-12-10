//! `session_list` answered from Central's person session list (`sessions/DEL-22`, R38): one
//! `listPersonSessions` call over the Person-Link, never the link to the daemon. Each answer
//! also refreshes the link's addresses, so a read names each session's attachment as Central
//! knows it now.
//!
//! One page is read (Central's page is at most 100 sessions). The screen's reply shape has
//! no field to say more pages follow; a list with a page after it is taken as partial, so it
//! updates the sessions it names without dropping the others.

use std::sync::Arc;

use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_gateway_contract::session_list_wire::{
    ListedSession, SessionListReply, TitleFilter,
};
use fleet_identity_protocol::SessionTitle;
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};
use super::central_session_list::{CentralListError, CentralSessionListSource};
use super::link_session_addresses::ReplaceableLinkSessions;

/// Central's person session list for the far Mac at `endpoint`.
pub struct PersonLinkSessionList {
    client: Arc<CentralPersonLinkClient>,
    addresses: ReplaceableLinkSessions,
    endpoint: EndpointRef,
    machine_id: workspace_ids::MachineId,
}

impl PersonLinkSessionList {
    pub fn new(
        client: Arc<CentralPersonLinkClient>,
        addresses: ReplaceableLinkSessions,
        endpoint: EndpointRef,
        machine_id: workspace_ids::MachineId,
    ) -> Self {
        Self {
            client,
            addresses,
            endpoint,
            machine_id,
        }
    }

    /// Reads Central's list, refreshes the link's addresses from it, and answers it.
    pub async fn refresh(
        &self,
        filter: Option<&TitleFilter>,
    ) -> Result<SessionListReply, CentralListError> {
        let title_contains = filter
            .map(|filter| SessionTitle::try_from(filter.as_str().to_owned()))
            .transpose()
            .map_err(|_| CentralListError::MalformedReply)?;
        let unfiltered = title_contains.is_none();
        let page = self
            .client
            .list_person_sessions(title_contains)
            .await
            .map_err(|error| match error {
                PersonLinkError::CallRefused(kind) => CentralListError::Refused(kind),
                other => CentralListError::Unreachable(other.to_string()),
            })?;
        self.addresses.replace_from_summaries(
            &self.endpoint,
            &self.machine_id,
            &page.sessions,
            unfiltered && page.next.is_none(),
        );
        Ok(SessionListReply {
            sessions: page
                .sessions
                .iter()
                .map(|summary| ListedSession {
                    machine_id: summary.read_address.machine_id.to_string(),
                    session_id: summary.read_address.session_id.to_string(),
                    title: summary
                        .title
                        .as_ref()
                        .map(|title| title.as_str().to_owned())
                        .unwrap_or_default(),
                })
                .collect(),
        })
    }
}

impl CentralSessionListSource for PersonLinkSessionList {
    fn list<'call>(
        &'call self,
        filter: Option<&'call TitleFilter>,
        cancellation: CancellationToken,
    ) -> BoxFuture<'call, Result<SessionListReply, CentralListError>> {
        Box::pin(async move {
            tokio::select! {
                () = cancellation.cancelled() => Err(CentralListError::Cancelled),
                reply = self.refresh(filter) => reply,
            }
        })
    }
}
