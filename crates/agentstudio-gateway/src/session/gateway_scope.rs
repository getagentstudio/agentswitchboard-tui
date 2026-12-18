//! Routing scope. The daemon independently authorizes the link session and history
//! against the workspace capability ticket.
use agentstudio_gateway_contract::session_list_wire::SessionListReply;
use std::collections::BTreeSet;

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
    // Track A only, until PersonSessionSummary carries endpoint_id.
    #[cfg(feature = "staged-authority")]
    pub session_endpoints: std::collections::BTreeMap<String, String>,
}

impl SessionRoutes {
    pub fn endpoint_for(&self, id: &str) -> Option<EndpointRef> {
        match &self.scope {
            GatewayScope::Single(target) => {
                (target.session_id == id).then(|| target.endpoint.clone())
            }
            GatewayScope::Endpoint(endpoint) => Some(endpoint.clone()),
            #[cfg(feature = "staged-authority")]
            GatewayScope::Machine { service_id, .. } => Some(EndpointRef {
                service_id: service_id.clone(),
                endpoint_id: self.session_endpoints.get(id)?.clone(),
            }),
            #[cfg(not(feature = "staged-authority"))]
            GatewayScope::Machine { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "gateway_scope_test.rs"]
mod tests;
