//! One session source over several machines' links. Each machine keeps its own link, retries
//! and tickets, so a call to a machine that is away fails alone and at once.
use super::link_session_addresses::ReplaceableLinkSessions;
use super::link_session_source::LinkSessionSource;
use crate::session::gateway_scope::GatewayScope;
use crate::session::session_source::{
    DrivingCall, ObservationStream, SessionSource, SessionSourceError, SourcePageOutcome,
    SourcePageRequest, SourceReadError, SourceSearchRequest, SourceSearchResult,
};
use agentstudio_gateway_contract::{
    session_command_wire::SessionCommandResult,
    session_contract::{InspectArguments, InspectResult, ObserveArguments, SessionRef},
    session_focus_wire::SessionFocusResult,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use tokio_util::sync::CancellationToken;
use workspace_ids::MachineId;

/// Routes each call to the machine that owns its session. Clones share one pool, so links
/// can come and go while a server serves.
pub struct MultiMachineLinkRouter<S = LinkSessionSource> {
    scope: Arc<GatewayScope>,
    addresses: ReplaceableLinkSessions,
    links: Arc<RwLock<BTreeMap<MachineId, Arc<S>>>>,
    /// The newest switch any machine accepted: the screen counts its switches once (R10).
    newest_switch: Arc<Mutex<u64>>,
}

impl<S> Clone for MultiMachineLinkRouter<S> {
    fn clone(&self) -> Self {
        Self {
            scope: self.scope.clone(),
            addresses: self.addresses.clone(),
            links: self.links.clone(),
            newest_switch: self.newest_switch.clone(),
        }
    }
}

impl<S: SessionSource> MultiMachineLinkRouter<S> {
    /// A router with no links yet: every call in `scope` is unavailable until `install_link`.
    pub fn new(scope: GatewayScope, addresses: ReplaceableLinkSessions) -> Self {
        Self {
            scope: Arc::new(scope),
            addresses,
            links: Arc::default(),
            newest_switch: Arc::default(),
        }
    }

    /// Serves `machine_id` through `link` from now on, in place of any earlier link.
    pub fn install_link(&self, machine_id: MachineId, link: Arc<S>) {
        self.links
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(machine_id, link);
    }

    /// Makes `machine_id` unavailable. The other machines keep serving.
    pub fn withdraw_link(&self, machine_id: &MachineId) {
        self.links
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(machine_id);
    }

    /// Makes `machine_id` unavailable only while `source` is the link serving it, so whoever
    /// installed that one never takes away a link that replaced it.
    pub fn withdraw_link_if_same(&self, machine_id: &MachineId, source: &Arc<S>) {
        let mut links = self.links.write().unwrap_or_else(PoisonError::into_inner);
        if links
            .get(machine_id)
            .is_some_and(|installed| Arc::ptr_eq(installed, source))
        {
            links.remove(machine_id);
        }
    }

    /// Serves `machine_id` through `link` unless another link already does.
    pub(super) fn install_link_if_vacant(&self, machine_id: MachineId, link: Arc<S>) {
        self.links
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(machine_id)
            .or_insert(link);
    }

    fn link_of_machine(&self, machine_id: &MachineId) -> Result<Arc<S>, SessionSourceError> {
        self.links
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(machine_id)
            .cloned()
            .ok_or(SessionSourceError::Unavailable)
    }

    fn link_of_session(&self, target: &SessionRef) -> Result<Arc<S>, SessionSourceError> {
        let (machine_id, _) = self
            .addresses
            .machine_and_link_session(target)
            .ok_or_else(|| match self.addresses.lookup_state(target) {
                super::link_session_addresses::AddressLookup::DirectoryLoading => {
                    SessionSourceError::Unavailable
                }
                _ => SessionSourceError::Denied,
            })?;
        self.link_of_machine(&machine_id)
    }

    pub(super) fn addresses(&self) -> &ReplaceableLinkSessions {
        &self.addresses
    }

    fn newest_switch(&self) -> MutexGuard<'_, u64> {
        self.newest_switch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S: SessionSource> SessionSource for MultiMachineLinkRouter<S> {
    async fn local_activity(
        &self,
        target: SessionRef,
        cancel: CancellationToken,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        match self.link_of_session(&target) {
            Ok(link) => link.local_activity(target, cancel).await,
            Err(_) => agentstudio_gateway_contract::session_activity::Activity::Unknown,
        }
    }
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<InspectResult, SessionSourceError> {
        self.link_of_session(&request.target)?
            .inspect(request)
            .await
    }

    async fn observe(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
    ) -> Result<ObservationStream, SessionSourceError> {
        self.observe_with_page(request, cancellation, None).await
    }
    async fn observe_with_page(
        &self,
        request: ObserveArguments,
        cancellation: CancellationToken,
        baseline: Option<&mut Option<crate::session::session_source::SourcePage>>,
    ) -> Result<ObservationStream, SessionSourceError> {
        self.link_of_session(&request.target)?
            .observe_with_page(request, cancellation, baseline)
            .await
    }

    async fn read_page(
        &self,
        request: SourcePageRequest,
        cancellation: CancellationToken,
    ) -> Result<SourcePageOutcome, SourceReadError> {
        self.link_of_session(&request.target)?
            .read_page(request, cancellation)
            .await
    }

    /// A search names an endpoint and no session, so the scope says whose it is.
    async fn search(
        &self,
        request: SourceSearchRequest,
        cancellation: CancellationToken,
    ) -> Result<SourceSearchResult, SourceReadError> {
        let machine_id = self
            .scope
            .machine_for_endpoint(&request.endpoint)
            .ok_or(SessionSourceError::Denied)?;
        self.link_of_machine(&machine_id)?
            .search(request, cancellation)
            .await
    }

    /// The screen is told once for all machines, so every link must take structured bodies.
    fn supports_structured_staging(&self) -> bool {
        let links = self.links.read().unwrap_or_else(PoisonError::into_inner);
        !links.is_empty()
            && links
                .values()
                .all(|link| link.supports_structured_staging())
    }

    fn reachable(
        &self,
        endpoint: &agentstudio_gateway_contract::session_contract::EndpointRef,
    ) -> bool {
        self.scope
            .machine_for_endpoint(endpoint)
            .and_then(|id| self.link_of_machine(&id).ok())
            .is_some_and(|link| link.reachable(endpoint))
    }
    fn client_tools_available(&self) -> bool {
        true
    }
    async fn client_tool(
        &self,
        tool: agentstudio_gateway_contract::session_commands_ext_wire::ClientTool,
        cancel: CancellationToken,
    ) -> Result<serde_json::Value, SessionSourceError> {
        use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
        let link = match &tool {
            ClientTool::SessionStartOptions { endpoint, .. } => {
                let machine = self
                    .scope
                    .machine_for_endpoint(endpoint)
                    .ok_or(SessionSourceError::Denied)?;
                self.link_of_machine(&machine)?
            }
            _ => self.link_of_session(tool.target().ok_or(SessionSourceError::Denied)?)?,
        };
        link.client_tool(tool, cancel).await
    }
    async fn drive(&self, call: DrivingCall) -> Result<SessionCommandResult, SessionSourceError> {
        self.link_of_session(call.target())?.drive(call).await
    }

    /// A machine only knows the switches it was sent, so a late one is refused here, before
    /// its machine could take it. Only a switch its machine accepted takes a number, so one
    /// that failed can be tried again; one answered after a newer was accepted is late.
    async fn switch_focus(
        &self,
        target: SessionRef,
        switch_number: u64,
    ) -> Result<SessionFocusResult, SessionSourceError> {
        let link = self.link_of_session(&target)?;
        let refused = |current_switch_number| SessionFocusResult {
            accepted: false,
            current_switch_number,
        };
        let current = *self.newest_switch();
        if switch_number <= current {
            return Ok(refused(current));
        }
        let reply = link.switch_focus(target, switch_number).await?;
        let mut newest = self.newest_switch();
        if !reply.accepted {
            return Ok(refused((*newest).max(reply.current_switch_number)));
        }
        if switch_number <= *newest {
            return Ok(refused(*newest));
        }
        *newest = switch_number;
        Ok(SessionFocusResult {
            accepted: true,
            current_switch_number: switch_number,
        })
    }
}

#[cfg(test)]
#[path = "multi_machine_link_router_test.rs"]
mod tests;

#[cfg(test)]
#[path = "loopback_macs_test.rs"]
mod loopback_macs;

#[cfg(test)]
#[path = "loopback_ticket_desk_test.rs"]
mod loopback_ticket_desk;

#[cfg(test)]
#[path = "multi_machine_loopback_test.rs"]
mod loopback_tests;
