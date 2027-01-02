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
    NotKnown,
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

pub use switchboard_session_calls::session_account::{
    AccountEligibility, AccountModelFamily, AccountStateChangedPayload, AccountSwitchPhase,
    AccountSwitchRefusalCode, AccountSwitchTiming, AccountSwitchWarning, SessionAccountOption,
    SessionAccountOptions, SessionAccountOptionsResponse, SessionAccountQuotaSummary,
    SessionAccountRoutingMode, SessionAccountSwitchOutcome, SessionAccountSwitchResponse,
    SessionAccountSwitchState,
};
pub use switchboard_session_calls::session_client::{
    self as client, FileFilter, SessionCapabilities,
};
pub use switchboard_session_calls::side_question;
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SideFork {
    pub child: SessionRef,
    pub lease_id: String,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SideKeep {
    pub kept: KeptSession,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeptSession {
    pub session: SessionRef,
}
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SideDispose {
    pub disposed: bool,
}
pub use switchboard_session_calls::{CommandResponse, StageResponse};
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Compatibility {
    OlderRouter,
}
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum Routed<T> {
    Older(Compatibility),
    Reply(T),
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
    SessionAccountOptions {
        target: SessionRef,
    },
    SessionAccountSwitch {
        target: SessionRef,
        request_id: String,
        target_profile_id: Option<String>,
        timing: AccountSwitchTiming,
    },
    SessionSideQuestion {
        target: SessionRef,
        request_id: String,
        question: String,
    },
    SessionSideQuestionCancel {
        target: SessionRef,
        request_id: String,
    },
    SessionSideQuestionStatus {
        target: SessionRef,
        request_id: String,
    },
    SessionSideFork {
        target: SessionRef,
        request_id: String,
    },
    SessionSideKeep {
        target: SessionRef,
        request_id: String,
        lease_id: String,
    },
    SessionSideDispose {
        target: SessionRef,
        request_id: String,
        lease_id: String,
    },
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

impl ClientTool {
    pub fn target(&self) -> Option<&SessionRef> {
        match self {
            Self::SessionStartOptions { .. } => None,
            Self::SessionSideQuestion { target, .. }
            | Self::SessionSideQuestionCancel { target, .. }
            | Self::SessionSideQuestionStatus { target, .. }
            | Self::SessionSideFork { target, .. }
            | Self::SessionSideKeep { target, .. }
            | Self::SessionSideDispose { target, .. }
            | Self::SessionAccountOptions { target }
            | Self::SessionAccountSwitch { target, .. }
            | Self::SessionCapabilities { target }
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
