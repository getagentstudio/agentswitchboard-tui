use super::central_person_link::{CentralPersonLinkClient, SendPhase};
use crate::session::session_workspace_ext::SessionWorkspaceExtSource;
use crate::{
    ports::central_endpoint::CentralEndpointTarget, remote::person_link_settings::PersonLinkUrl,
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{
        SessionAgentProgram, SessionCapabilitiesArguments, SessionCapabilitiesReply,
        SessionCreateAccess, SessionCreateArguments, SessionCreateRefusalReason as Reason,
        SessionCreateReply as Reply, SessionFsFindArguments, SessionFsFindReply,
        SessionFsRefusalReason,
    },
    session_contract::{EndpointRef, SessionRef},
};
use central_link_protocol::{
    CentralLinkRpc,
    session_create_rpc::{
        CreateRemoteSessionRefusal as Refusal, CreateRemoteSessionReply as RemoteReply,
        CreateRemoteSessionRequest as Request, CreateSessionRpc, RemoteSessionAccess,
        is_forbidden_remote_mode,
    },
};
use fleet_identity_protocol::HarnessKind;
use fleet_rpc::Envelope;
use futures_util::future::BoxFuture;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct LinkWorkspaceExtSource<T: CentralEndpointTarget = PersonLinkUrl>(
    pub Arc<CentralPersonLinkClient<T>>,
);

fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && !path.contains('\0')
        && !path.split('/').any(|part| part == "..")
}

fn request_for(args: SessionCreateArguments) -> Option<Request> {
    let id = uuid::Uuid::parse_str(&args.operation_id).ok()?;
    if args.delegate
        || id.get_version_num() != 7
        || id.get_variant() != uuid::Variant::RFC4122
        || id.to_string() != args.operation_id
        || !valid_path(&args.working_directory)
        || args.work_roots.len() > 64
        || !args.work_roots.iter().all(|path| valid_path(path))
        || is_forbidden_remote_mode(&args.mode)
        || [
            Some(&args.mode),
            args.model.as_ref(),
            args.effort.as_ref(),
            args.fast.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|s| s.trim().is_empty() || s.len() > 128 || s.contains('\0'))
    {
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
        SendPhase::Attempted => Reply::Refused {
            reason: Reason::ExecutionFailed,
            detail: "Outcome unknown after send; retry with the same operationId".into(),
        },
    }
}

impl<T: CentralEndpointTarget> SessionWorkspaceExtSource for LinkWorkspaceExtSource<T> {
    fn create_session(
        &self,
        args: SessionCreateArguments,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Reply> {
        Box::pin(async move {
            let Some(body) = request_for(args) else {
                return Reply::Refused {
                    reason: Reason::InvalidArguments,
                    detail: "Invalid remote session arguments".into(),
                };
            };
            let request = CreateSessionRpc::request(Envelope {
                target: self.0.organization().clone(),
                body,
            });
            match self.0.create_once(request, cancel).await {
                Ok(reply) => CreateSessionRpc::take_reply(reply)
                    .filter(|r| &r.target == self.0.organization())
                    .map_or_else(
                        || unavailable(SendPhase::Attempted),
                        |r| local_reply(r.body),
                    ),
                Err(phase) => unavailable(phase),
            }
        })
    }
    fn capabilities(
        &self,
        _: SessionCapabilitiesArguments,
        _: CancellationToken,
    ) -> BoxFuture<'_, SessionCapabilitiesReply> {
        Box::pin(async {
            SessionCapabilitiesReply::Unavailable {
                reason: "No provider endpoint in Central's session list".into(),
            }
        })
    }
    fn fs_find(
        &self,
        _: SessionFsFindArguments,
        _: CancellationToken,
    ) -> BoxFuture<'_, SessionFsFindReply> {
        Box::pin(async {
            SessionFsFindReply::Refused {
                reason: SessionFsRefusalReason::CapabilityUnavailable,
                detail: "File search is unavailable on Person-Link".into(),
            }
        })
    }
}
#[cfg(test)]
#[path = "person_link_session_create_test.rs"]
mod tests;
