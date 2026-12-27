//! Validate workspace tool arguments before handing a call to its optional source.
use super::{
    GatewayCallOutcome,
    tool_json_encoding::{encode_tool_response, refusal},
};
use crate::session::{
    gateway_scope::GatewayScope,
    session_workspace_ext::{SessionWorkspaceExtSource, valid_create},
};
use agentstudio_gateway_contract::{
    local_gateway_wire::EnvelopeCode,
    session_commands_ext_wire::{
        SessionCreateArguments, SessionCreateRefusalReason, SessionCreateReply,
    },
};
use agentstudio_link_core::request_ids::uuid_v7;
use tokio_util::sync::CancellationToken;

const UNAVAILABLE: &str = "Workspace operations are unavailable on this gateway";

pub(super) fn relative_entry(path: &str) -> bool {
    !path.contains(['\0', '\\'])
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
        && !path.split('/').next().is_some_and(|s| s.contains(':'))
}

pub(super) fn start_machine(
    scope: &GatewayScope,
    source: &dyn SessionWorkspaceExtSource,
    endpoint: &agentstudio_gateway_contract::session_contract::EndpointRef,
    workspace: &str,
) -> Option<workspace_ids::MachineId> {
    if !scope.allows_endpoint(endpoint) {
        return None;
    }
    let machine = match scope {
        GatewayScope::Single(_) => None,
        GatewayScope::Endpoint(_) | GatewayScope::Machine { .. } => source.start_machine(),
        GatewayScope::MultiMachine { .. } => scope.machine_for_endpoint(endpoint),
    }?;
    source
        .admits_workspace(&machine, workspace)
        .then_some(machine)
}

pub(super) async fn answer_workspace_tool(
    tool: &str,
    arguments: &str,
    scope: &GatewayScope,
    source: Option<&dyn SessionWorkspaceExtSource>,
    context: super::DispatchContext<'_>,
    cancellation: CancellationToken,
) -> GatewayCallOutcome {
    let id = context.id.clone();
    match tool {
        "session_create" => {
            if matches!(scope, GatewayScope::Single(_)) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            let Ok(args) = serde_json::from_str::<SessionCreateArguments>(arguments) else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !scope.allows_endpoint(&args.endpoint) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            let reply = if !valid_create(&args) {
                SessionCreateReply::Refused {
                    reason: SessionCreateRefusalReason::InvalidArguments,
                    detail: "Invalid remote session settings".into(),
                }
            } else if let Some(source) = source {
                let machine = args
                    .workspace_id
                    .as_deref()
                    .and_then(|workspace| start_machine(scope, source, &args.endpoint, workspace));
                let Some(machine) = machine else {
                    return refusal(EnvelopeCode::ScopeDenied);
                };
                if machine.to_string() != args.target_machine_id {
                    return refusal(EnvelopeCode::ScopeDenied);
                }
                let endpoint = args.endpoint.clone();
                context.record(
                    "session_create",
                    format!(" operation={}", args.operation_id),
                );
                let created = source.create_session(args, cancellation).await;
                if let SessionCreateReply::Created {
                    target,
                    provider_endpoint,
                    central_session_id,
                } = &created
                    && (!target.is_valid()
                        || target.endpoint != endpoint
                        || *provider_endpoint != endpoint
                        || !uuid_v7(central_session_id))
                {
                    return refusal(EnvelopeCode::ProtocolError);
                }
                created
            } else {
                SessionCreateReply::Refused {
                    reason: SessionCreateRefusalReason::CapabilityUnavailable,
                    detail: UNAVAILABLE.into(),
                }
            };
            encode_tool_response(id, reply, false)
        }
        _ => refusal(EnvelopeCode::ScopeDenied),
    }
}

#[cfg(test)]
#[path = "workspace_dispatch_test.rs"]
mod tests;
