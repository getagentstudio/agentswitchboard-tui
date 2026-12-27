//! Local workspace tools. The gateway checks scope before calling a workspace source.
use crate::session_contract::{EndpointRef, SessionRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SessionAgentProgram {
    Codex,
    Claude,
    Cursor,
    Antigravity,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SessionCreateAccess {
    WriteRestricted,
    WorkspaceWrite,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCreateArguments {
    pub operation_id: String,
    pub target_machine_id: String,
    pub endpoint: EndpointRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub agent_program: SessionAgentProgram,
    pub working_directory: String,
    pub access: SessionCreateAccess,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<String>,
    pub work_roots: Vec<String>,
    pub delegate: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "status",
    rename_all_fields = "camelCase",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum SessionCreateReply {
    Created {
        target: SessionRef,
        central_session_id: String,
        provider_endpoint: EndpointRef,
    },
    Refused {
        reason: SessionCreateRefusalReason,
        detail: String,
    },
}

/// Central's execution failure message travels in the local refusal's detail.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SessionCreateRefusalReason {
    AuthenticationRequired,
    CallerMismatch,
    WorkspaceRequired,
    WorkspaceNotFound,
    WorkspaceNotActive,
    WorkspaceNotAllowed,
    CrossWorkspaceDelegateDenied,
    MachineOwnerNotMember,
    CreatorNotAllowed,
    ParentNotActive,
    ParentIsDelegate,
    FullAccessForbidden,
    MachineOffline,
    MachineDoesNotHandleCreate,
    UnsupportedProgram,
    ExecutionFailed,
    CapabilityUnavailable,
    OperationConflict,
    InvalidArguments,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCapabilitiesArguments {
    pub target: SessionRef,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "status",
    rename_all_fields = "camelCase",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum SessionCapabilitiesReply {
    Ready {
        capabilities: Box<SessionCapabilities>,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCapabilities {
    pub agent_name: String,
    pub agent_version: String,
    pub agent_program: SessionAgentProgram,
    pub remote_working_directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_target: Option<SessionCreateTarget>,
    pub supports_create: bool,
    pub supports_effort_in_prompt: bool,
    pub supports_skills: bool,
    pub supports_slash_commands: bool,
    pub supports_file_search: bool,
    pub supports_attachments: bool,
    pub supports_structured_staging: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<String>,
    pub models: Vec<SessionModel>,
    pub modes: Vec<String>,
    pub skills: Vec<String>,
    pub commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bounds: Option<SessionSizeBounds>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCreateTarget {
    pub target_machine_id: String,
    pub endpoint: EndpointRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    pub agent_program: SessionAgentProgram,
    pub default_working_directory: String,
    pub default_mode: String,
    pub default_access: SessionCreateAccess,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionModel {
    pub id: String,
    pub efforts: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSizeBounds {
    pub max_prompt_bytes: u32,
    pub max_attachment_bytes: u32,
    pub max_parts: u32,
    pub allowed_media_types: Vec<String>,
    pub measured: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFsFindArguments {
    pub target: SessionRef,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_type: Option<SessionFsEntryType>,
    pub limit: u32,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "status",
    rename_all_fields = "camelCase",
    rename_all = "camelCase",
    deny_unknown_fields
)]
pub enum SessionFsFindReply {
    Ready {
        entries: Vec<SessionFsEntry>,
        truncated: bool,
    },
    Refused {
        reason: SessionFsRefusalReason,
        detail: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SessionFsRefusalReason {
    CapabilityUnavailable,
    InvalidArguments,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionFsEntry {
    pub path: String,
    pub entry_type: SessionFsEntryType,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SessionFsEntryType {
    File,
    Directory,
}

/// Local routing is removed before the daemon supplies the Router address.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(
    tag = "tool",
    content = "arguments",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ClientTool {
    SessionCapabilities {
        target: SessionRef,
    },
    SessionStartOptions {
        endpoint: EndpointRef,
        workspace_id: String,
    },
    SessionFilesFind {
        target: SessionRef,
        query: String,
        kind: FileFilter,
        limit: u8,
    },
    SessionSettingsChange {
        target: SessionRef,
        model: Option<String>,
        effort: Option<String>,
        mode: Option<String>,
    },
    SessionAttachmentBegin {
        target: SessionRef,
        request_id: String,
        expires_at_ms: u64,
        encoded_len: u64,
        sha256_hex: String,
        media_type: String,
        name: String,
    },
    SessionAttachmentAppend {
        target: SessionRef,
        stage_id: String,
        offset: u64,
        piece: String,
    },
    SessionAttachmentFinalize {
        target: SessionRef,
        stage_id: String,
    },
    SessionAttachmentCancel {
        target: SessionRef,
        stage_id: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum FileFilter {
    File,
    Directory,
    Any,
}
impl ClientTool {
    pub fn target(&self) -> Option<&SessionRef> {
        match self {
            Self::SessionStartOptions { .. } => None,
            Self::SessionCapabilities { target }
            | Self::SessionFilesFind { target, .. }
            | Self::SessionSettingsChange { target, .. }
            | Self::SessionAttachmentBegin { target, .. }
            | Self::SessionAttachmentAppend { target, .. }
            | Self::SessionAttachmentFinalize { target, .. }
            | Self::SessionAttachmentCancel { target, .. } => Some(target),
        }
    }
}
pub const ATTACHMENT_APPEND: &str = "session_attachment_append";
pub const ATTACHMENT_PIECE_BYTES: usize = 256 * 1024;

#[cfg(test)]
#[path = "session_commands_ext_wire_test.rs"]
mod tests;
