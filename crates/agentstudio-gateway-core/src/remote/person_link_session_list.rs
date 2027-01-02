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
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::session::gateway_scope::SessionEndpointResolver;
use agentstudio_gateway_contract::session_list_wire::{
    DirectoryRead, ListedSession, SessionListReply, TitleFilter,
};
use fleet_identity_protocol::SessionTitle;
use futures_util::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use super::central_person_link::{CentralPersonLinkClient, PersonLinkError};
use super::central_session_list::{CentralListError, CentralSessionListSource};
use super::link_session_addresses::{CentralAnchorUpdate, ReplaceableLinkSessions};

/// Bounds each refresh to at most 3,200 summaries at Central's page limit.
pub const MAX_SESSION_PAGES: usize = 32;
pub const SESSION_LIST_REFRESH_BUDGET: Duration = Duration::from_secs(20);

// SessionTime has already validated the fixed-width UTC calendar fields.
fn registration_millis(time: &fleet_identity_protocol::SessionTime) -> Option<u64> {
    let field = |range: std::ops::Range<usize>| time.as_str().get(range)?.parse::<u64>().ok();
    let year = field(0..4)?;
    let month = usize::try_from(field(5..7)?).ok()?;
    let day = field(8..10)?;
    let leap_days = |y: u64| y / 4 - y / 100 + y / 400;
    let leap = leap_days(year) - leap_days(year.checked_sub(1)?);
    let months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let days = year.checked_sub(1970)? * 365 + leap_days(year - 1) - leap_days(1969)
        + months.get(..month.checked_sub(1)?)?.iter().sum::<u64>()
        + day
        - 1;
    Some(
        (((days * 24 + field(11..13)?) * 60 + field(14..16)?) * 60 + field(17..19)?) * 1000
            + field(20..23)?,
    )
}

/// Central's person session list for the far Mac at `endpoint`.
pub struct PersonLinkSessionList<T: CentralEndpointTarget = PersonLinkUrl> {
    client: Arc<CentralPersonLinkClient<T>>,
    addresses: ReplaceableLinkSessions,
    routes: Box<dyn SessionEndpointResolver>,
    machine_id: workspace_ids::MachineId,
    listed_machines: ListedMachines,
    local: bool,
    clock: Arc<dyn LinkClock>,
    walk: tokio::sync::Mutex<()>,
    initial: tokio::sync::OnceCell<()>,
    initial_error: Mutex<Option<CentralListError>>,
}

enum InitialWalkStop {
    Truncated,
    Failed(CentralListError),
}

/// Which machines' sessions the list keeps. Any other machine's are dropped unread.
#[derive(Clone, Copy)]
enum ListedMachines {
    /// Only the list's own machine.
    Own,
    /// Every machine its routes serve.
    Routed,
}

impl<T: CentralEndpointTarget> PersonLinkSessionList<T> {
    fn listed_session(
        routes: &dyn SessionEndpointResolver,
        machine_id: &workspace_ids::MachineId,
        summary: &central_link_protocol::person_link_rpc::PersonSessionSummary,
    ) -> ListedSession {
        use central_link_protocol::person_link_rpc::PersonSessionState;
        ListedSession {
            session_state: Some(
                match summary.session_state {
                    PersonSessionState::Active => "active",
                    PersonSessionState::Detached => "detached",
                    PersonSessionState::Ended => "ended",
                }
                .into(),
            ),
            registered_at_ms: registration_millis(&summary.registered_at),
            machine_label: (&summary.read_address.machine_id == machine_id)
                .then(|| "this-mac".into()),
            endpoint: routes.endpoint_for(summary, &summary.read_address.machine_id),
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
        addresses.start_loading();
        Self {
            initial: Default::default(),
            initial_error: Default::default(),
            walk: Default::default(),
            client,
            addresses,
            routes: Box::new(routes),
            machine_id,
            listed_machines: ListedMachines::Own,
            local: true,
            clock,
        }
    }

    /// A static remote peer carries no evidence of a local enrollment.
    pub fn remote_peer(mut self) -> Self {
        self.local = false;
        self
    }

    /// Lists the sessions of every machine `routes` serves. Only `local_machine_id`'s are
    /// labelled as this Mac; the others keep their machine id and no label.
    pub fn new_multi_machine(
        client: Arc<CentralPersonLinkClient<T>>,
        addresses: ReplaceableLinkSessions,
        routes: impl SessionEndpointResolver,
        local_machine_id: workspace_ids::MachineId,
        clock: Arc<dyn LinkClock>,
    ) -> Self {
        Self {
            listed_machines: ListedMachines::Routed,
            ..Self::new(client, addresses, routes, local_machine_id, clock)
        }
    }

    fn keeps_machine(&self, machine_id: &workspace_ids::MachineId) -> bool {
        match self.listed_machines {
            ListedMachines::Own => machine_id == &self.machine_id,
            ListedMachines::Routed => self.routes.serves_machine(machine_id),
        }
    }

    /// Reads Central's list, refreshes the link's addresses from it, and answers it.
    pub async fn refresh(
        &self,
        filter: Option<&TitleFilter>,
    ) -> Result<SessionListReply, CentralListError> {
        self.walk_pages(filter, false).await
    }

    pub async fn initial_refresh(&self) -> Result<(), CentralListError> {
        let walk = self
            .initial
            .get_or_try_init(|| async {
                let result = self.refresh(None).await;
                *self
                    .initial_error
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = result.as_ref().err().cloned();
                match result {
                    Ok(reply) if reply.partial => Err(InitialWalkStop::Truncated),
                    Ok(_) => Ok(()),
                    Err(error) => Err(InitialWalkStop::Failed(error)),
                }
            })
            .await;
        // A truncated walk published usable rows, but the next reader must retry it.
        match walk {
            Ok(_) | Err(InitialWalkStop::Truncated) => Ok(()),
            Err(InitialWalkStop::Failed(error)) => Err(error),
        }
    }

    pub async fn refresh_catchup_page(&self) -> Result<SessionListReply, CentralListError> {
        self.walk_pages(None, true).await
    }

    async fn walk_pages(
        &self,
        filter: Option<&TitleFilter>,
        catchup: bool,
    ) -> Result<SessionListReply, CentralListError> {
        let _walk = self.walk.lock().await;
        self.addresses.begin_walk();
        let result = self.fetch_pages(filter, catchup).await;
        if result.is_err() && filter.is_none() {
            self.addresses.fail_walk();
        }
        result
    }

    async fn fetch_pages(
        &self,
        filter: Option<&TitleFilter>,
        catchup: bool,
    ) -> Result<SessionListReply, CentralListError> {
        let refresh_deadline = self.clock.now().after(SESSION_LIST_REFRESH_BUDGET);
        let title_contains = filter
            .map(|filter| SessionTitle::try_from(filter.as_str().to_owned()))
            .transpose()
            .map_err(|_| CentralListError::MalformedReply)?;
        let unfiltered = title_contains.is_none();
        let had_complete_walk = self.addresses.load_state().has_complete_walk();
        let known_addresses = if catchup {
            self.addresses.known_addresses()
        } else {
            HashSet::new()
        };
        let mut collected = Vec::new();
        let mut seen_addresses = HashSet::new();
        let mut seen_cursors = Vec::new();
        let mut cursor = None;
        let mut reached_end = false;
        let mut bridged_known = false;
        let page_limit = if catchup && known_addresses.is_empty() && !had_complete_walk {
            1
        } else {
            MAX_SESSION_PAGES
        };
        for page_index in 0..page_limit {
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
            let page = match page_result {
                Ok(page) => page,
                Err(_) if page_index > 0 => break,
                Err(error) => {
                    return Err(match error {
                        PersonLinkError::Credential(
                            super::person_link_settings::CredentialAcquisitionError::LoginRequired {
                                ..
                            }
                            | super::person_link_settings::CredentialAcquisitionError::LoginPauseSuperseded,
                        ) => CentralListError::Refused("login-required"),
                        PersonLinkError::CallRefused(kind) => CentralListError::Refused(kind),
                        other => CentralListError::Unreachable(other.to_string()),
                    });
                }
            };
            let mut page_overlaps_known = false;
            for summary in page.sessions {
                let address = &summary.read_address;
                if self.keeps_machine(&address.machine_id) {
                    if catchup
                        && known_addresses.contains(&(
                            address.machine_id.clone(),
                            address.session_id.as_str().to_owned(),
                        ))
                    {
                        page_overlaps_known = true;
                    }
                    if seen_addresses
                        .insert((address.machine_id.clone(), address.session_id.clone()))
                    {
                        collected.push(summary);
                    }
                }
            }
            if catchup && !known_addresses.is_empty() && page_overlaps_known {
                bridged_known = true;
                break;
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
        let complete = unfiltered && reached_end && !catchup;
        let catchup_finished = reached_end || bridged_known;
        let rows: Vec<_> = collected
            .iter()
            .map(|summary| {
                let mut row = Self::listed_session(self.routes.as_ref(), &self.machine_id, summary);
                if !self.local {
                    row.machine_label = None;
                }
                row
            })
            .collect();
        if unfiltered {
            let anchors = if complete {
                CentralAnchorUpdate::Replace
            } else if catchup_finished {
                CentralAnchorUpdate::Extend
            } else {
                CentralAnchorUpdate::Keep
            };
            self.addresses.replace_from_machines(
                self.routes.as_ref(),
                |machine| self.keeps_machine(machine),
                &collected,
                complete,
                Some(rows),
                anchors,
            );
            let mut reply = self.cached_reply(refresh_deadline).await?;
            // A truncated membership/initial walk cannot prove removal, and a truncated
            // catch-up cannot prove freshness, even when the cached directory was complete.
            if (!catchup && !reached_end) || (catchup && !catchup_finished) {
                reply.partial = true;
            }
            Ok(reply)
        } else {
            self.addresses.replace_from_machines(
                self.routes.as_ref(),
                |machine| self.keeps_machine(machine),
                &collected,
                false,
                None,
                CentralAnchorUpdate::Keep,
            );
            Ok(self.with_grants(rows, !reached_end, refresh_deadline).await)
        }
    }

    async fn cached_reply(
        &self,
        deadline: agentstudio_link_core::LinkInstant,
    ) -> Result<SessionListReply, CentralListError> {
        let (sessions, state) = self.addresses.cached();
        Ok(self
            .with_grants(sessions, !state.has_complete_walk(), deadline)
            .await)
    }

    async fn with_grants(
        &self,
        sessions: Vec<ListedSession>,
        partial: bool,
        refresh_deadline: agentstudio_link_core::LinkInstant,
    ) -> SessionListReply {
        use agentstudio_gateway_contract::session_list_wire::{ListedMachine, ListedWorkspace};
        let mut ids = std::collections::BTreeSet::new();
        let machines = self
            .routes
            .directory(&self.machine_id)
            .into_iter()
            .filter(|(id, _)| self.keeps_machine(id))
            .map(|(id, endpoints)| {
                ids.extend(
                    self.client
                        .active_workspaces(&id)
                        .into_iter()
                        .map(|workspace| (id.to_string(), workspace)),
                );
                ListedMachine {
                    machine_id: id.to_string(),
                    this_mac: self.local && id == self.machine_id,
                    reachable: false,
                    endpoints,
                    label: None,
                }
            })
            .collect::<Vec<_>>();
        let names = self
            .client
            .granted_workspace_names(&ids, refresh_deadline)
            .await;
        let workspaces = ids
            .into_iter()
            .map(|(machine_id, workspace_id)| ListedWorkspace {
                machine_id: Some(machine_id),
                name: names.get(&workspace_id).cloned().flatten(),
                workspace_id,
            })
            .collect();
        SessionListReply {
            workspaces: (!machines.is_empty()).then_some(workspaces),
            machines: (!machines.is_empty()).then_some(machines),
            workspace_filter_applied: None,
            partial,
            sessions,
        }
    }
}

impl<T: CentralEndpointTarget> CentralSessionListSource for PersonLinkSessionList<T> {
    fn directory(
        &self,
        mode: DirectoryRead,
        cancellation: CancellationToken,
    ) -> BoxFuture<'_, Result<SessionListReply, CentralListError>> {
        Box::pin(async move {
            let read = async {
                match mode {
                    DirectoryRead::Membership => self.refresh(None).await,
                    DirectoryRead::Catchup => self.refresh_catchup_page().await,
                    DirectoryRead::AwaitInitial | DirectoryRead::Cached => {
                        if mode == DirectoryRead::AwaitInitial && self.initial.get().is_none() {
                            self.initial_refresh().await?;
                        }
                        if self.addresses.load_state()
                            == super::link_session_addresses::DirectoryLoadState::Failed
                            && let Some(error) = self
                                .initial_error
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .clone()
                        {
                            return Err(error);
                        }
                        self.cached_reply(self.clock.now()).await
                    }
                }
            };
            tokio::select! {biased; ()=cancellation.cancelled()=>Err(CentralListError::Cancelled), result=read=>result}
        })
    }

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
