//! Validate workspace tool arguments before handing a call to its optional source.
use super::{
    GatewayCallOutcome,
    tool_json_encoding::{encode_tool_response, refusal},
};
use crate::session::{
    gateway_scope::GatewayScope,
    session_workspace_ext::{SessionWorkspaceExtSource, is_forbidden_remote_mode},
};
use agentstudio_gateway_contract::{
    local_gateway_wire::EnvelopeCode,
    session_commands_ext_wire::{
        SessionCapabilitiesArguments, SessionCapabilitiesReply, SessionCreateArguments,
        SessionCreateRefusalReason, SessionCreateReply, SessionFsFindArguments, SessionFsFindReply,
        SessionFsRefusalReason,
    },
};
use tokio_util::sync::CancellationToken;

const UNAVAILABLE: &str = "Workspace operations are unavailable on this gateway";

pub(super) fn uuid_v7(id: &str) -> bool {
    uuid::Uuid::try_parse(id).is_ok_and(|value| {
        value.get_version_num() == 7
            && value.get_variant() == uuid::Variant::RFC4122
            && value.to_string() == id
    })
}

pub(super) fn setting(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.contains('\0')
}

fn absolute_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && !path.contains('\0')
        && !path.split('/').any(|segment| segment == "..")
}

pub(super) fn relative_entry(path: &str) -> bool {
    !path.contains(['\0', '\\'])
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
        && !path.split('/').next().is_some_and(|s| s.contains(':'))
}

fn valid_create(args: &SessionCreateArguments) -> bool {
    !args.delegate
        && uuid_v7(&args.operation_id)
        && uuid_v7(&args.target_machine_id)
        && args.workspace_id.as_deref().is_none_or(uuid_v7)
        && absolute_path(&args.working_directory)
        && setting(&args.mode)
        && !is_forbidden_remote_mode(&args.mode)
        && [&args.model, &args.effort, &args.fast]
            .into_iter()
            .all(|s| s.as_deref().is_none_or(setting))
        && args.work_roots.len() <= 64
        && args.work_roots.iter().all(|root| absolute_path(root))
}

pub(super) async fn answer_workspace_tool(
    tool: &str,
    arguments: &str,
    scope: &GatewayScope,
    source: Option<&dyn SessionWorkspaceExtSource>,
    structured_staging: bool,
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
        "session_capabilities" => {
            let Ok(args) = serde_json::from_str::<SessionCapabilitiesArguments>(arguments) else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !args.target.is_valid() || !scope.allows(&args.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            context.record("session_capabilities", String::new());
            let mut reply = match source {
                Some(source) => source.capabilities(args, cancellation).await,
                None => SessionCapabilitiesReply::Unavailable {
                    reason: UNAVAILABLE.into(),
                },
            };
            if let SessionCapabilitiesReply::Ready { capabilities } = &mut reply {
                capabilities.supports_structured_staging = structured_staging;
                if matches!(scope, GatewayScope::Single(_))
                    || !capabilities.supports_create
                    || capabilities
                        .create_target
                        .as_ref()
                        .is_none_or(|t| !scope.allows_endpoint(&t.endpoint))
                {
                    capabilities.supports_create = false;
                    capabilities.create_target = None;
                }
            }
            encode_tool_response(id, reply, false)
        }
        "session_fs_find" => {
            let Ok(args) = serde_json::from_str::<SessionFsFindArguments>(arguments) else {
                return refusal(EnvelopeCode::InvalidFrame);
            };
            if !args.target.is_valid() || !scope.allows(&args.target) {
                return refusal(EnvelopeCode::ScopeDenied);
            }
            let limit = args.limit;
            let reply = if !(1..=100).contains(&limit)
                || args.query.len() > 256
                || args.query.contains('\0')
            {
                SessionFsFindReply::Refused {
                    reason: SessionFsRefusalReason::InvalidArguments,
                    detail: "Invalid file search".into(),
                }
            } else if let Some(source) = source {
                context.record("session_fs_find", String::new());
                let reply = source.fs_find(args, cancellation).await;
                if let SessionFsFindReply::Ready { entries, .. } = &reply
                    && (entries.len() > limit as usize
                        || entries.iter().any(|entry| !relative_entry(&entry.path)))
                {
                    return refusal(EnvelopeCode::ProtocolError);
                }
                reply
            } else {
                SessionFsFindReply::Refused {
                    reason: SessionFsRefusalReason::CapabilityUnavailable,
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
