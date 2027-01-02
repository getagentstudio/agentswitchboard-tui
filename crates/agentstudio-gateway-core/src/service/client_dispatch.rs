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
use agentstudio_link_core::request_ids::uuid_v7;
use tokio_util::sync::CancellationToken;

// The Router counts staged bytes after base64 encoding. Per-agent limits
// can lower this ceiling and are checked by the Router at admission.
const MAX_ENCODED_BYTES: u64 = 64 * 1024 * 1024;

pub(super) struct ClientAccess<'a> {
    pub scope: &'a GatewayScope,
    pub extension: Option<&'a dyn crate::session::session_workspace_ext::SessionWorkspaceExtSource>,
    pub catalog: &'a super::start_catalog::StartCatalog,
}

pub(super) async fn dispatch(
    source: &impl SessionSource,
    access: ClientAccess<'_>,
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
    let ClientAccess {
        scope,
        extension,
        catalog,
    } = access;
    let mut machine = None;
    let permitted = match &tool {
        Tool::SessionStartOptions {
            endpoint,
            workspace_id,
        } => {
            if !uuid_v7(workspace_id) {
                return refusal(EnvelopeCode::InvalidFrame);
            }
            machine = extension.and_then(|ext| {
                super::workspace_dispatch::start_machine(scope, ext, endpoint, workspace_id)
            });
            machine.is_some()
        }
        _ => tool
            .target()
            .is_some_and(|target| target.is_valid() && scope.allows(target)),
    };
    if !permitted {
        return refusal(EnvelopeCode::ScopeDenied);
    }
    let valid = match &tool {
        Tool::SessionStartOptions { .. } => true,
        Tool::SessionSideQuestion {
            request_id,
            question,
            ..
        } => {
            uuid_v7(request_id)
                && agentstudio_gateway_contract::session_command_wire::valid_side_question(question)
        }
        Tool::SessionSideQuestionCancel { request_id, .. }
        | Tool::SessionSideQuestionStatus { request_id, .. }
        | Tool::SessionSideFork { request_id, .. } => uuid_v7(request_id),
        Tool::SessionSideKeep {
            request_id,
            lease_id,
            ..
        }
        | Tool::SessionSideDispose {
            request_id,
            lease_id,
            ..
        } => {
            uuid_v7(request_id)
                && !lease_id.trim().is_empty()
                && !lease_id.chars().any(char::is_control)
        }
        Tool::SessionFilesFind { query, limit, .. } => {
            (1..=100).contains(limit) && query.len() <= 256 && !query.contains('\0')
        }
        Tool::SessionAttachmentBegin {
            request_id,
            encoded_len,
            name,
            media_type,
            sha256_hex,
            ..
        } => {
            uuid_v7(request_id)
                && !matches!(name.as_str(), "" | "." | "..")
                && name.len() <= 200
                && !name.contains(['/', '\\'])
                && !name.chars().any(char::is_control)
                && media_type.len() <= 100
                && matches!(
                    media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/pdf"
                )
                && sha256_hex.len() == 64
                && sha256_hex
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                && (1..=MAX_ENCODED_BYTES).contains(encoded_len)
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
            .all(|s| crate::session::session_workspace_ext::setting(s)),
        Tool::SessionCapabilities { .. } | Tool::SessionAccountOptions { .. } => true,
        Tool::SessionAccountSwitch {
            request_id,
            target_profile_id,
            ..
        } => {
            uuid_v7(request_id)
                && target_profile_id.as_deref().is_none_or(|id| {
                    !id.trim().is_empty() && id.len() <= 128 && !id.chars().any(char::is_control)
                })
        }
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
            let reply = match machine {
                Some(mac) => catalog.fill(mac, reply),
                None => reply,
            };
            encode_tool_response(id, reply, false)
        }
        Err(error) => encode_source_error(id, error),
    }
}
