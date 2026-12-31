use super::central_person_link::{CentralPersonLinkClient, SendPhase};
use crate::session::session_workspace_ext::SessionWorkspaceExtSource;
use crate::{
    ports::central_endpoint::CentralEndpointTarget, remote::person_link_settings::PersonLinkUrl,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionAgentProgram, SessionCreateAccess, SessionCreateArguments,
        SessionCreateRefusalReason as Reason, SessionCreateReply as Reply,
    },
    session_contract::{EndpointRef, SessionRef},
};
use central_link_protocol::{
    CentralLinkRpc,
    session_create_rpc::{
        CreateRemoteSessionRefusal as Refusal, CreateRemoteSessionReply as RemoteReply,
        CreateRemoteSessionRequest as Request, CreateSessionRpc, RemoteSessionAccess,
    },
};
use fleet_identity_protocol::HarnessKind;
use fleet_rpc::Envelope;
use futures_util::future::BoxFuture;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct LinkWorkspaceExtSource<T: CentralEndpointTarget = PersonLinkUrl>(
    pub Arc<CentralPersonLinkClient<T>>,
    pub workspace_ids::MachineId,
    pub super::link_session_addresses::ReplaceableLinkSessions,
);

fn request_for(args: SessionCreateArguments) -> Option<Request> {
    if !crate::session::session_workspace_ext::valid_create(&args) {
        return None;
    }
    Some(Request {
        operation_id: args.operation_id,
        target_machine_id: args.target_machine_id.parse().ok()?,
        workspace_id: args.workspace_id.map(|id| id.parse()).transpose().ok()?,
        agent_program: match args.agent_program {
            SessionAgentProgram::Codex => HarnessKind::Codex,
            SessionAgentProgram::Claude => HarnessKind::Claude,
            SessionAgentProgram::Cursor => HarnessKind::Cursor,
            SessionAgentProgram::Antigravity => HarnessKind::Antigravity,
        },
        working_directory: args.working_directory,
        access: match args.access {
            SessionCreateAccess::WriteRestricted => RemoteSessionAccess::WriteRestricted,
            SessionCreateAccess::WorkspaceWrite => RemoteSessionAccess::WorkspaceWrite,
        },
        mode: args.mode,
        model: args.model,
        effort: args.effort,
        fast: args.fast,
        work_roots: args.work_roots,
        caller_session: None,
        delegate: false,
    })
}
fn local_reply(reply: RemoteReply) -> Reply {
    match reply {
        RemoteReply::Created {
            target,
            provider_endpoint,
            central_session_id,
        } => {
            let endpoint = EndpointRef {
                service_id: provider_endpoint.service_id,
                endpoint_id: provider_endpoint.endpoint_id,
            };
            Reply::Created {
                target: SessionRef {
                    endpoint: endpoint.clone(),
                    session_id: target.session_id.to_string(),
                },
                provider_endpoint: endpoint,
                central_session_id: central_session_id.to_string(),
            }
        }
        RemoteReply::Refused { reason } => {
            let reason = match reason {
                Refusal::AuthenticationRequired {} => Reason::AuthenticationRequired,
                Refusal::CallerMismatch {} => Reason::CallerMismatch,
                Refusal::WorkspaceRequired {} => Reason::WorkspaceRequired,
                Refusal::WorkspaceNotFound {} => Reason::WorkspaceNotFound,
                Refusal::WorkspaceNotActive {} => Reason::WorkspaceNotActive,
                Refusal::WorkspaceNotAllowed {} => Reason::WorkspaceNotAllowed,
                Refusal::CrossWorkspaceDelegateDenied {} => Reason::CrossWorkspaceDelegateDenied,
                Refusal::MachineOwnerNotMember {} => Reason::MachineOwnerNotMember,
                Refusal::CreatorNotAllowed {} => Reason::CreatorNotAllowed,
                Refusal::ParentNotActive {} => Reason::ParentNotActive,
                Refusal::ParentIsDelegate {} => Reason::ParentIsDelegate,
                Refusal::FullAccessForbidden {} => Reason::FullAccessForbidden,
                Refusal::MachineOffline {} => Reason::MachineOffline,
                Refusal::MachineRequiresUpdate { .. } => {
                    return Reply::Refused {
                        reason: Reason::CapabilityUnavailable,
                        detail: "Update Switchboard on the selected Mac before starting a session."
                            .into(),
                    };
                }
                Refusal::MachineDoesNotHandleCreate {} => Reason::MachineDoesNotHandleCreate,
                Refusal::UnsupportedProgram {} => Reason::UnsupportedProgram,
                Refusal::ExecutionFailed { message } => {
                    return Reply::Refused {
                        reason: Reason::ExecutionFailed,
                        detail: message,
                    };
                }
            };
            Reply::Refused {
                reason,
                detail: format!("Central refused session creation ({reason:?})"),
            }
        }
    }
}

fn unavailable(phase: SendPhase) -> Reply {
    match phase {
        SendPhase::BeforeSend => Reply::Refused {
            reason: Reason::CapabilityUnavailable,
            detail: "Person-Link is unavailable before sending createSession".into(),
        },
        SendPhase::Attempted => Reply::NotKnown,
    }
}

impl<T: CentralEndpointTarget> SessionWorkspaceExtSource for LinkWorkspaceExtSource<T> {
    fn start_machine(&self) -> Option<workspace_ids::MachineId> {
        Some(self.1.clone())
    }
    fn admits_workspace(&self, machine: &workspace_ids::MachineId, workspace: &str) -> bool {
        self.0
            .active_workspaces(machine)
            .iter()
            .any(|id| id == workspace)
    }
    fn create_session(
        &self,
        args: SessionCreateArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            let requested = args.endpoint.clone();
            let Some(body) = request_for(args) else {
                return Reply::Refused {
                    reason: Reason::InvalidArguments,
                    detail: "Invalid remote session arguments".into(),
                };
            };
            let workspace = body.workspace_id.as_ref().map(ToString::to_string);
            let machine = body.target_machine_id.clone();
            let request = CreateSessionRpc::request(Envelope {
                target: self.0.organization().clone(),
                body,
            });
            match self.0.create_once(request, cancel).await {
                Ok(reply) => CreateSessionRpc::take_reply(reply)
                    .filter(|r| &r.target == self.0.organization())
                    .map_or_else(
                        || unavailable(SendPhase::Attempted),
                        |r| {
                            // A reply for another machine cannot grant a local read address.
                            if let RemoteReply::Created { target, .. } = &r.body
                                && target.machine_id != machine
                            {
                                return Reply::NotKnown;
                            }
                            let reply = local_reply(r.body);
                            if let Reply::Created {
                                target,
                                central_session_id,
                                ..
                            } = &reply
                                && target.endpoint == requested
                                && let Ok(central_id) = central_session_id.parse()
                            {
                                self.2.record_created(
                                    target.clone(),
                                    machine,
                                    Some(central_id),
                                    workspace,
                                    None,
                                );
                            }
                            reply
                        },
                    ),
                Err(phase) => unavailable(phase),
            }
        })
    }
}
#[cfg(test)]
#[path = "person_link_session_create_test.rs"]
mod tests;
