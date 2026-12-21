//! Routing scope. The daemon independently authorizes the link session and history
//! against the workspace capability ticket.
use agentstudio_gateway_contract::session_list_wire::SessionListReply;
use central_link_protocol::person_link_rpc::{PersonSessionState, PersonSessionSummary};
use fleet_identity_protocol::HarnessKind;
use std::collections::BTreeSet;
use workspace_ids::MachineId;

use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};

/// The sessions one gateway may read, search and focus. A target outside it is refused before
/// any source is asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GatewayScope {
    /// One attached session (Stage 1's local gateway).
    Single(SessionRef),
    /// Every session of one machine's endpoint: the screen's tabs of that machine (M11).
    Endpoint(EndpointRef),
    #[non_exhaustive]
    Machine {
        service_id: String,
        endpoints: BTreeSet<String>,
    },
}

impl GatewayScope {
    pub fn machine(service_id: String, endpoints: BTreeSet<String>) -> Result<Self, &'static str> {
        if endpoints.is_empty()
            || !endpoints.iter().all(|id| {
                SessionRef {
                    endpoint: EndpointRef {
                        service_id: service_id.clone(),
                        endpoint_id: id.clone(),
                    },
                    session_id: "s".into(),
                }
                .is_valid()
            })
        {
            return Err("invalid machine endpoint set");
        }
        Ok(Self::Machine {
            service_id,
            endpoints,
        })
    }

    pub fn allows(&self, target: &SessionRef) -> bool {
        match self {
            Self::Single(allowed) => allowed == target,
            Self::Endpoint(_) | Self::Machine { .. } => self.allows_endpoint(&target.endpoint),
        }
    }

    pub fn allows_endpoint(&self, endpoint: &EndpointRef) -> bool {
        match self {
            Self::Single(allowed) => &allowed.endpoint == endpoint,
            Self::Endpoint(allowed) => allowed == endpoint,
            Self::Machine {
                service_id,
                endpoints,
            } => service_id == &endpoint.service_id && endpoints.contains(&endpoint.endpoint_id),
        }
    }

    pub(crate) fn filter_list(
        &self,
        mut reply: SessionListReply,
        workspace: Option<&str>,
    ) -> SessionListReply {
        let source_empty = reply.sessions.is_empty();
        let source_has_workspace_ids = reply.sessions.iter().any(|row| row.workspace_id.is_some());
        reply.sessions.retain(|row| {
            if let Self::Single(target) = self
                && target.session_id != row.session_id
            {
                return false;
            }
            row.endpoint
                .as_ref()
                .is_none_or(|ep| self.allows_endpoint(ep))
        });
        reply.workspace_filter_applied = workspace.map(|requested| {
            let available = source_empty || source_has_workspace_ids;
            if available {
                reply
                    .sessions
                    .retain(|row| row.workspace_id.as_deref() == Some(requested));
            }
            available
        });
        reply
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionRoutes {
    pub scope: GatewayScope,
}

/// Router's built-in endpoints. Codex is registered by the host in
/// `collaboration_runtime/startup_composition.rs`, outside the ACP provider set.
pub const fn canonical_endpoint_id(program: HarnessKind) -> &'static str {
    match program {
        HarnessKind::Antigravity => "antigravity-local",
        HarnessKind::Claude => "claude-local",
        HarnessKind::Codex => "codex-local",
        HarnessKind::Cursor => "cursor-local",
    }
}

/// Security extension point. Only staged desktop builds may supply a session map.
pub trait SessionEndpointResolver: Send + Sync + 'static {
    fn endpoint_for(
        &self,
        summary: &PersonSessionSummary,
        scoped_machine_id: &MachineId,
    ) -> Option<EndpointRef>;

    /// Static and legacy lists carry no authoritative harness.
    fn endpoint_for_session_id(&self, id: &str) -> Option<EndpointRef>;
}

impl SessionEndpointResolver for SessionRoutes {
    fn endpoint_for(
        &self,
        summary: &PersonSessionSummary,
        scoped_machine_id: &MachineId,
    ) -> Option<EndpointRef> {
        if &summary.read_address.machine_id != scoped_machine_id
            || summary.session_state == PersonSessionState::Detached
        {
            return None;
        }
        match &self.scope {
            GatewayScope::Machine {
                service_id,
                endpoints,
            } => {
                let endpoint_id = canonical_endpoint_id(summary.agent_program.clone());
                endpoints.contains(endpoint_id).then(|| EndpointRef {
                    service_id: service_id.clone(),
                    endpoint_id: endpoint_id.to_owned(),
                })
            }
            GatewayScope::Single(_) | GatewayScope::Endpoint(_) => {
                self.endpoint_for_session_id(summary.read_address.session_id.as_str())
            }
        }
    }

    fn endpoint_for_session_id(&self, id: &str) -> Option<EndpointRef> {
        match &self.scope {
            GatewayScope::Single(target) => {
                (target.session_id == id).then(|| target.endpoint.clone())
            }
            GatewayScope::Endpoint(endpoint) => Some(endpoint.clone()),

            GatewayScope::Machine { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "gateway_scope_test.rs"]
mod tests;
