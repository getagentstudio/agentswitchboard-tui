//! Validate the local scope before choosing a machine, and validate file results before release.
use super::{
    GatewayCallOutcome,
    tool_json_encoding::{encode_source_error, encode_tool_response, refusal},
};
use crate::session::{gateway_scope::GatewayScope, session_source::SessionSource};
use agentstudio_gateway_contract::{
    local_gateway_wire::{EnvelopeCode, RequestId},
    session_commands_ext_wire::{ATTACHMENT_PIECE_BYTES, ClientTool as Tool},
};
use tokio_util::sync::CancellationToken;

pub(super) async fn dispatch(
    source: &impl SessionSource,
    scope: &GatewayScope,
    extension: Option<&dyn crate::session::session_workspace_ext::SessionWorkspaceExtSource>,
    id: RequestId,
    name: &str,
    arguments: &str,
    cancel: CancellationToken,
) -> GatewayCallOutcome {
    let Ok(tool) =
        serde_json::from_str::<Tool>(&format!(r#"{{"tool":"{name}","arguments":{arguments}}}"#))
    else {
        return refusal(EnvelopeCode::InvalidFrame);
    };
    let permitted = match &tool {
        Tool::SessionStartOptions { endpoint, .. } => {
            !matches!(scope, GatewayScope::Single(_)) && scope.allows_endpoint(endpoint)
        }
        _ => tool
            .target()
            .is_some_and(|target| target.is_valid() && scope.allows(target)),
    };
    if !permitted {
        return refusal(EnvelopeCode::ScopeDenied);
    }
    let valid = match &tool {
        Tool::SessionStartOptions { workspace_id, .. } => {
            super::workspace_dispatch::uuid_v7(workspace_id)
        }
        Tool::SessionFilesFind { query, limit, .. } => {
            (1..=100).contains(limit) && query.len() <= 256 && !query.contains('\0')
        }
        Tool::SessionAttachmentBegin {
            request_id,
            encoded_len,
            ..
        } => {
            super::workspace_dispatch::uuid_v7(request_id)
                && *encoded_len > 0
                && encoded_len.is_multiple_of(4)
        }
        Tool::SessionAttachmentAppend {
            piece,
            stage_id,
            offset,
            ..
        } => {
            !stage_id.is_empty()
                && stage_id.len() <= 128
                && !piece.is_empty()
                && piece.len() <= ATTACHMENT_PIECE_BYTES
                && piece.len().is_multiple_of(4)
                && piece.is_ascii()
                && offset.is_multiple_of(
                    agentstudio_link_wire::wire_limits::STAGE_PIECE_MAX_BYTES as u64,
                )
        }
        Tool::SessionAttachmentFinalize { stage_id, .. }
        | Tool::SessionAttachmentCancel { stage_id, .. } => {
            !stage_id.is_empty() && stage_id.len() <= 128
        }
        Tool::SessionSettingsChange {
            model,
            mode,
            effort,
            ..
        } => [model, mode, effort]
            .into_iter()
            .flatten()
            .all(|s| super::workspace_dispatch::setting(s)),
        Tool::SessionCapabilities { .. } => true,
    };
    if !valid {
        return refusal(EnvelopeCode::InvalidFrame);
    }
    let limit = match &tool {
        Tool::SessionFilesFind { limit, .. } => Some(*limit),
        _ => None,
    };
    let result = if source.client_tools_available() {
        source.client_tool(tool, cancel).await
    } else if let Some(ext) = extension {
        ext.client_tool(tool, cancel).await
    } else {
        Err(crate::session::session_source::SessionSourceError::Unavailable)
    };
    match result {
        Ok(reply) => {
            if let Some(limit) = limit
                && let Some(entries) = reply.get("entries").and_then(serde_json::Value::as_array)
                && (entries.len() > usize::from(limit)
                    || entries.iter().any(|entry| {
                        !entry
                            .get("path")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(super::workspace_dispatch::relative_entry)
                    }))
            {
                return refusal(EnvelopeCode::ProtocolError);
            }
            encode_tool_response(id, reply, false)
        }
        Err(error) => encode_source_error(id, error),
    }
}
