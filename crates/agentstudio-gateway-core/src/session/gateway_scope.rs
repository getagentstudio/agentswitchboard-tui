//! Routing scope. The daemon independently authorizes the link session and history
//! against the workspace capability ticket.
use agentstudio_gateway_contract::session_list_wire::SessionListReply;
use central_link_protocol::person_link_rpc::{PersonSessionState, PersonSessionSummary};
use fleet_identity_protocol::HarnessKind;
use std::collections::{BTreeMap, BTreeSet};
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
    /// Every admitted endpoint of several machines, each under its own service id.
    #[non_exhaustive]
    MultiMachine {
        machines: BTreeMap<MachineId, MachineScope>,
    },
}

/// One machine's admitted endpoints within a `MultiMachine` scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MachineScope {
    pub service_id: String,
    pub endpoints: BTreeSet<String>,
}

impl MachineScope {
    fn can_be_named(&self) -> bool {
        !self.endpoints.is_empty()
            && self.endpoints.iter().all(|id| {
                SessionRef {
                    endpoint: self.endpoint(id),
                    session_id: "s".into(),
                }
                .is_valid()
            })
    }

    fn endpoint(&self, endpoint_id: &str) -> EndpointRef {
        EndpointRef {
            service_id: self.service_id.clone(),
            endpoint_id: endpoint_id.to_owned(),
        }
    }

    fn admits(&self, endpoint: &EndpointRef) -> bool {
        self.service_id == endpoint.service_id && self.endpoints.contains(&endpoint.endpoint_id)
    }
}

impl GatewayScope {
    pub fn machine(service_id: String, endpoints: BTreeSet<String>) -> Result<Self, &'static str> {
        let machine = MachineScope {
            service_id,
            endpoints,
        };
        if !machine.can_be_named() {
            return Err("invalid machine endpoint set");
        }
        Ok(Self::Machine {
            service_id: machine.service_id,
            endpoints: machine.endpoints,
        })
    }

    /// Refuses two machines under one service id: an endpoint would then name neither.
    pub fn multi_machine(
        machines: BTreeMap<MachineId, MachineScope>,
    ) -> Result<Self, &'static str> {
        if machines.is_empty() || !machines.values().all(MachineScope::can_be_named) {
            return Err("invalid machine endpoint set");
        }
        let services: BTreeSet<_> = machines.values().map(|scope| &scope.service_id).collect();
        if services.len() != machines.len() {
            return Err("two machines share a service id");
        }
        Ok(Self::MultiMachine { machines })
    }

    /// The machine that serves `endpoint`. Only a `MultiMachine` scope can tell machines
    /// apart; every other scope answers none.
    pub fn machine_for_endpoint(&self, endpoint: &EndpointRef) -> Option<MachineId> {
        let Self::MultiMachine { machines } = self else {
            return None;
        };
        machines
            .iter()
            .find(|(_, scope)| scope.admits(endpoint))
            .map(|(machine, _)| machine.clone())
    }

    pub fn allows(&self, target: &SessionRef) -> bool {
        match self {
            Self::Single(allowed) => allowed == target,
            Self::Endpoint(_) | Self::Machine { .. } | Self::MultiMachine { .. } => {
                self.allows_endpoint(&target.endpoint)
            }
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
            Self::MultiMachine { .. } => self.machine_for_endpoint(endpoint).is_some(),
        }
    }

    pub(crate) fn filter_list(
        &self,
        mut reply: SessionListReply,
        workspace: Option<&str>,
    ) -> SessionListReply {
        if matches!(self, Self::Single(_)) {
            reply.machines = None;
            reply.workspaces = None;
        }
        if let Some(machines) = &mut reply.machines {
            machines.retain_mut(|machine| {
                machine.endpoints.retain(|ep| {
                    self.allows_endpoint(ep)
                        && self
                            .machine_for_endpoint(ep)
                            .is_none_or(|id| id.to_string() == machine.machine_id)
                });
                !machine.endpoints.is_empty()
            });
            if machines.is_empty() {
                reply.workspaces = None;
            }
        }
        if let Some(workspaces) = &mut reply.workspaces {
            workspaces.retain(|w| {
                workspace.is_none_or(|id| w.workspace_id == id)
                    && w.machine_id.as_ref().is_none_or(|id| {
                        reply
                            .machines
                            .as_ref()
                            .is_some_and(|machines| machines.iter().any(|m| m.machine_id == *id))
                    })
            });
        }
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

    fn directory(&self, _local: &MachineId) -> Vec<(MachineId, Vec<EndpointRef>)> {
        Vec::new()
    }
    /// Whether a multi-machine list keeps this machine's sessions. A resolver that never
    /// says so keeps none.
    fn serves_machine(&self, _machine_id: &MachineId) -> bool {
        false
    }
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
            GatewayScope::MultiMachine { machines } => {
                let endpoint = machines
                    .get(&summary.read_address.machine_id)?
                    .endpoint(canonical_endpoint_id(summary.agent_program.clone()));
                self.scope.allows_endpoint(&endpoint).then_some(endpoint)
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

            GatewayScope::Machine { .. } | GatewayScope::MultiMachine { .. } => None,
        }
    }

    fn directory(&self, local: &MachineId) -> Vec<(MachineId, Vec<EndpointRef>)> {
        match &self.scope {
            GatewayScope::Single(_) => vec![],
            GatewayScope::Endpoint(ep) => vec![(local.clone(), vec![ep.clone()])],
            GatewayScope::Machine {
                service_id,
                endpoints,
            } => vec![(
                local.clone(),
                endpoints
                    .iter()
                    .map(|endpoint_id| EndpointRef {
                        service_id: service_id.clone(),
                        endpoint_id: endpoint_id.clone(),
                    })
                    .collect(),
            )],
            GatewayScope::MultiMachine { machines } => machines
                .iter()
                .map(|(id, machine)| {
                    (
                        id.clone(),
                        machine
                            .endpoints
                            .iter()
                            .map(|ep| machine.endpoint(ep))
                            .collect(),
                    )
                })
                .collect(),
        }
    }
    fn serves_machine(&self, machine_id: &MachineId) -> bool {
        matches!(&self.scope, GatewayScope::MultiMachine { machines } if machines.contains_key(machine_id))
    }
}

#[cfg(test)]
#[path = "gateway_scope_test.rs"]
mod tests;
