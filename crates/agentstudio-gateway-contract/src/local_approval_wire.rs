//! The screen's approval and question tools (`R51`, `M16`): `session_approvals_list` reads the
//! requests waiting on one session from Central's list for the signed-in person, and
//! `approval_decide` sends one answer to Central as that person. Neither ever crosses the link
//! to the daemon.
//!
//! The shapes here are the screen's: Central's offer is narrowed to what the TUI can render,
//! and each approval option says whether it may be offered as "Always" (`approvals/R20`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::session_contract::SessionRef;

/// Existing unavailable reason for gateways without an approval source.
pub const NO_APPROVAL_SOURCE: &str = "this gateway reads no approvals";
pub const TOO_MANY_REQUESTS: &str =
    "Too many requests are waiting to list them here. Open Switchboard on the web.";
pub const ANSWER_TOO_LONG: &str = "This answer is too long. It can hold up to 128 KB.";

impl GatewayQuestionAnswer {
    /// Central counts the encoded question answer, including its tag and fields array.
    #[must_use]
    pub fn fits_limit(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() <= 128 * 1024)
    }
}

/// The arguments of the `session_approvals_list` tool.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionApprovalsArguments {
    /// The session whose waiting requests are read.
    pub target: SessionRef,
}

/// Central's waiting requests for one session, or why they cannot be read. An unreadable list
/// is never reported as an empty one (`approvals/R15`).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SessionApprovalsReply {
    Ready { items: Vec<GatewayWaitingApproval> },
    Unavailable { reason: String },
}

/// One request waiting on the session, as the screen shows it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum GatewayWaitingApproval {
    ProviderApproval {
        request_id: String,
        title: String,
        description: Option<String>,
        subject: Option<String>,
        options: Vec<GatewayApprovalOption>,
    },
    ProviderToolRequest {
        request_id: String,
        title: String,
        tool: Option<String>,
        tool_kind: GatewayToolKind,
        input: GatewayToolInput,
        changes: Vec<GatewayProposedChange>,
        texts: Vec<String>,
        locations: Vec<GatewayLocation>,
        attachments: Vec<GatewayAttachment>,
        options: Vec<GatewayApprovalOption>,
    },
    NotShown {
        request_id: String,
    },
    ProviderQuestion {
        request_id: String,
        prompt: String,
        fields: Vec<GatewayQuestionField>,
    },
}

impl GatewayWaitingApproval {
    /// Central's id for the request.
    #[must_use]
    pub fn request_id(&self) -> &str {
        match self {
            Self::ProviderApproval { request_id, .. }
            | Self::NotShown { request_id }
            | Self::ProviderToolRequest { request_id, .. }
            | Self::ProviderQuestion { request_id, .. } => request_id,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GatewayToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum GatewayToolInput {
    Reported { json: String },
    NotReported {},
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayProposedChange {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayLocation {
    pub path: String,
    pub line: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GatewayAttachmentKind {
    Image,
    Audio,
    Resource,
    Terminal,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayAttachment {
    pub kind: GatewayAttachmentKind,
    pub name: Option<String>,
    pub size: Option<u64>,
}

/// What choosing an option does.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GatewayOptionEffect {
    Allow,
    Decline,
    Abort,
}

/// How long an option's effect lasts, as the agent's adapter states it (`approvals/R20`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GatewayOptionLifetime {
    ThisRequest,
    ThisTurn,
    ThisSession,
    KeptUntilChanged,
    /// The adapter could not establish how long it lasts or where it is kept.
    NotVerified,
}

/// One option of an approval.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayApprovalOption {
    /// Central's option number within its offer (1 to 255).
    pub id: u8,
    pub label: String,
    pub effect: GatewayOptionEffect,
    pub lasts: GatewayOptionLifetime,
    /// True only for an allow whose adapter states it is kept until changed and where it is
    /// kept; never for one that lasts this request or whose lifetime is not verified
    /// (`approvals/R20`, `R51` case 3).
    pub allow_always: bool,
}

/// One choice of a single- or multi-choice question field.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayChoiceOption {
    pub option_id: u8,
    pub label: String,
}

/// One field of a question.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum GatewayQuestionField {
    Text {
        field_id: u8,
        label: String,
        description: Option<String>,
        required: bool,
    },
    Number {
        field_id: u8,
        label: String,
        description: Option<String>,
        required: bool,
    },
    Boolean {
        field_id: u8,
        label: String,
        description: Option<String>,
        required: bool,
    },
    SingleChoice {
        field_id: u8,
        label: String,
        description: Option<String>,
        required: bool,
        options: Vec<GatewayChoiceOption>,
    },
    MultiChoice {
        field_id: u8,
        label: String,
        description: Option<String>,
        required: bool,
        options: Vec<GatewayChoiceOption>,
        /// The fewest choices an answer may hold.
        min: u8,
        /// The most choices an answer may hold.
        max: u8,
    },
}

/// The arguments of the `approval_decide` tool: one answer, sent once per operation id. The
/// same operation id sent again returns Central's saved result (`approvals/R2`).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalDecideArguments {
    /// The session the request waits on; it bounds the call to this gateway's scope.
    pub target: SessionRef,
    pub request_id: String,
    /// A lowercase UUIDv7 the screen mints per decision attempt and keeps on a retry.
    pub operation_id: String,
    pub answer: GatewayApprovalAnswer,
}

/// The answer to one request.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum GatewayApprovalAnswer {
    Approval { option_id: u8 },
    Question { answer: GatewayQuestionAnswer },
}

/// A question answered field by field, or declined.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum GatewayQuestionAnswer {
    Answered { fields: Vec<GatewayFieldAnswer> },
    Declined {},
}

/// The value given for one question field.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayFieldAnswer {
    pub field_id: u8,
    pub value: GatewayFieldValue,
}

/// A field value; a number travels as its exact decimal spelling.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum GatewayFieldValue {
    SelectedOptions { selected_option_ids: Vec<u8> },
    Text { value: String },
    Number { value: String },
    Boolean { value: bool },
}

/// Central's answer to one decision, with the reason the screen shows when it was not saved.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ApprovalDecideReply {
    /// This answer, or this operation sent before, is the one Central saved.
    SavedDecision {},
    /// Someone else's answer stands.
    AlreadyDecided { reason: String },
    /// The request ended before this answer.
    TooLate { reason: String },
    /// Central found the answer does not fit the offer.
    Invalid { reason: String },
    /// The request is not one this person may see.
    NotVisible { reason: String },
    /// This operation id was already used for a different answer.
    OperationConflict { reason: String },
    /// Central could not be asked.
    Unavailable { reason: String },
}
