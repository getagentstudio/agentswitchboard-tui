//! `session_list` answered from Central's person session list (`sessions/DEL-22`, R38) over
//! the Person-Link, never the link to the daemon. Each answer
//! also refreshes the link's addresses, so a read names each session's attachment as Central
//! knows it now.
//!
//! Only a complete, unfiltered walk can evict unseen addresses. The deadline, a repeated
//! cursor or the page limit ends the walk with the sessions seen so far.

use crate::{
    ports::central_endpoint::CentralEndpointTarget, remote::person_link_settings::PersonLinkUrl,
};
use agentstudio_link_core::LinkClock;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::session::gateway_scope::SessionEndpointResolver;
use agentstudio_gateway_contract::session_list_wire::{
    ListedSession, SessionListReply, TitleFilter,
};
use fleet_identity_protocol::SessionTitle;
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};
use super::central_session_list::{CentralListError, CentralSessionListSource};
use super::link_session_addresses::ReplaceableLinkSessions;

/// Bounds each refresh to at most 3,200 summaries at Central's page limit.
pub const MAX_SESSION_PAGES: usize = 32;
pub const SESSION_LIST_REFRESH_BUDGET: Duration = Duration::from_secs(20);

/// Central's person session list for the far Mac at `endpoint`.
pub struct PersonLinkSessionList<T: CentralEndpointTarget = PersonLinkUrl> {
    client: Arc<CentralPersonLinkClient<T>>,
    addresses: ReplaceableLinkSessions,
    routes: Box<dyn SessionEndpointResolver>,
    machine_id: workspace_ids::MachineId,
    clock: Arc<dyn LinkClock>,
}

impl<T: CentralEndpointTarget> PersonLinkSessionList<T> {
    fn listed_session(
        routes: &dyn SessionEndpointResolver,
        machine_id: &workspace_ids::MachineId,
        summary: &central_link_protocol::person_link_rpc::PersonSessionSummary,
    ) -> ListedSession {
        ListedSession {
            endpoint: routes.endpoint_for(summary, machine_id),
            workspace_id: Some(summary.workspace_id.to_string()),
            machine_id: summary.read_address.machine_id.to_string(),
            session_id: summary.read_address.session_id.to_string(),
            title: summary
                .title
                .as_ref()
                .map(|title| title.as_str().to_owned())
                .unwrap_or_default(),
        }
    }

    pub fn new(
        client: Arc<CentralPersonLinkClient<T>>,
        addresses: ReplaceableLinkSessions,
        routes: impl SessionEndpointResolver,
        machine_id: workspace_ids::MachineId,
        clock: Arc<dyn LinkClock>,
    ) -> Self {
        Self {
            client,
            addresses,
            routes: Box::new(routes),
            machine_id,
            clock,
        }
    }

    /// Reads Central's list, refreshes the link's addresses from it, and answers it.
    pub async fn refresh(
        &self,
        filter: Option<&TitleFilter>,
    ) -> Result<SessionListReply, CentralListError> {
        let refresh_deadline = self.clock.now().after(SESSION_LIST_REFRESH_BUDGET);
        let title_contains = filter
            .map(|filter| SessionTitle::try_from(filter.as_str().to_owned()))
            .transpose()
            .map_err(|_| CentralListError::MalformedReply)?;
        let unfiltered = title_contains.is_none();
        let mut collected = Vec::new();
        let mut seen_addresses = HashSet::new();
        let mut seen_cursors = Vec::new();
        let mut cursor = None;
        let mut reached_end = false;
        for page_index in 0..MAX_SESSION_PAGES {
            let page_result = tokio::select! {
                biased;
                () = self.clock.sleep_until(refresh_deadline) => {
                    if page_index == 0 {
                        return Err(CentralListError::Unreachable("session list refresh timed out".to_owned()));
                    }
                    break;
                }
                result = self.client.list_person_sessions_after(title_contains.clone(), cursor) => result,
            };
            let page = page_result.map_err(|error| match error {
                PersonLinkError::CallRefused(kind) => CentralListError::Refused(kind),
                other => CentralListError::Unreachable(other.to_string()),
            })?;
            for summary in page.sessions {
                let address = &summary.read_address;
                if address.machine_id == self.machine_id
                    && seen_addresses
                        .insert((address.machine_id.clone(), address.session_id.clone()))
                {
                    collected.push(summary);
                }
            }
            let Some(next) = page.next else {
                reached_end = true;
                break;
            };
            if seen_cursors.contains(&next) {
                break;
            }
            seen_cursors.push(next.clone());
            cursor = Some(next);
        }
        self.addresses.replace_from_summaries(
            self.routes.as_ref(),
            &self.machine_id,
            &collected,
            unfiltered && reached_end,
        );
        Ok(SessionListReply {
            workspace_filter_applied: None,
            partial: !reached_end,
            sessions: collected
                .iter()
                .map(|summary| {
                    Self::listed_session(self.routes.as_ref(), &self.machine_id, summary)
                })
                .collect(),
        })
    }
}

impl<T: CentralEndpointTarget> CentralSessionListSource for PersonLinkSessionList<T> {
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

#[cfg(test)]
#[path = "person_link_session_list_test.rs"]
pub(crate) mod tests;
