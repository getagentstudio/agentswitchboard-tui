use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::observation_records::{
    Cursor, EndReason, GapReason, OrderedRecord, RawRouterFollowFrame,
};

pub const VERSION_HEADER: &str = "agentstudio-wire-version";
pub const WIRE_VERSION: &str = "1";
pub const REQUEST_BYTES: usize = 256 * 1024;
/// The larger request bound of `session_command_submit` alone (M4): a prompt of up to 4 MiB of
/// text, the waiting list's per-session size (A18), with room for its JSON. A candidate until
/// A34 measures each side's reservation; every other tool keeps `REQUEST_BYTES`.
pub const COMMAND_REQUEST_BYTES: usize = 4 * 1024 * 1024 + 64 * 1024;
pub const RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ITEM_FRAME_BYTES: usize = 512 * 1024;
/// The response bound of the driving tools (M4). An answer may carry a submit's prompt text
/// back (R44), never more than its request's `COMMAND_REQUEST_BYTES`, and one Router reply of
/// at most `MAX_ITEM_FRAME_BYTES`. Both appear once as structured content and again inside that
/// content's JSON text, whose escaping can double every byte: three times both, plus room for
/// the envelope, so a prompt the gateway accepted always fits the answer that returns it.
pub const COMMAND_RESPONSE_BYTES: usize =
    3 * (COMMAND_REQUEST_BYTES + MAX_ITEM_FRAME_BYTES) + 64 * 1024;
pub const SSE_DATA_BYTES: usize = MAX_ITEM_FRAME_BYTES;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum RequestId {
    Text(String),
    Integer(i64),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRequest<T> {
    pub jsonrpc: String,
    pub id: RequestId,
    pub method: String,
    pub params: ToolParameters<T>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolParameters<T> {
    pub name: String,
    pub arguments: T,
}

#[derive(Clone, Copy, Debug, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EnvelopeCode {
    IncompatibleVersion,
    InvalidFrame,
    ScopeDenied,
    FrameTooLarge,
    ProtocolError,
    Unavailable,
}

#[derive(JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvelopeRefusal {
    pub envelope_error: EnvelopeError,
}

#[derive(JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvelopeError {
    pub code: EnvelopeCode,
    pub message: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_versions: Option<[&'static str; 1]>,
}

#[derive(Serialize)]
pub struct ToolResponse<T> {
    pub jsonrpc: &'static str,
    pub id: RequestId,
    pub result: ToolResult<T>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult<T> {
    pub content: [TextContent; 1],
    pub structured_content: T,
    pub is_error: bool,
}

#[derive(Serialize)]
pub struct TextContent {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub text: String,
}

#[derive(JsonSchema, Serialize)]
pub struct WireCursor {
    pub epoch: String,
    pub sequence: String,
}

impl From<Cursor> for WireCursor {
    fn from(cursor: Cursor) -> Self {
        Self {
            epoch: cursor.epoch.to_string(),
            sequence: cursor.sequence.to_string(),
        }
    }
}

#[derive(JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ItemPhase {
    History,
    Live,
}

#[derive(JsonSchema, Serialize)]
pub struct ItemFrame {
    pub phase: ItemPhase,
    pub cursor: WireCursor,
    pub record: OrderedRecord,
}

#[derive(JsonSchema, Serialize)]
pub struct SnapshotEndFrame {
    pub cursor: WireCursor,
}

#[derive(JsonSchema, Serialize)]
pub struct GapFrame {
    pub cursor: GapPosition,
    pub reason: GapReason,
}

#[derive(JsonSchema, Serialize)]
#[serde(untagged)]
pub enum GapPosition {
    Emitted(WireCursor),
    Unpositioned(()),
}

impl From<Option<Cursor>> for GapPosition {
    fn from(cursor: Option<Cursor>) -> Self {
        match cursor {
            Some(cursor) => Self::Emitted(cursor.into()),
            None => Self::Unpositioned(()),
        }
    }
}

#[derive(JsonSchema, Serialize)]
pub struct EndedFrame {
    pub reason: EndReason,
}

/// The `livePiece` frame: one unsaved piece of live text as the Router's follow frame, after
/// the live items before it (R7). It carries no cursor because it is not a position.
#[derive(JsonSchema, Serialize)]
pub struct LivePieceFrame {
    pub frame: RawRouterFollowFrame,
}

#[derive(JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatFrame {
    pub server_ts_ms: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtocolErrorFrame {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginLinkState {
    Connected,
    Reconnecting { as_of_ms: u64 },
    CatchingUp { as_of_ms: u64 },
    Lost { reason: String, as_of_ms: u64 },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginApprovalState {
    None,
    Unavailable { reason: String },
    WaitingApproval { count: u32, message: String },
    WaitingQuestion { count: u32, message: String },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginStatusRequest {
    pub session_id: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginStatusResponse {
    pub link: PluginLinkState,
    pub approval: PluginApprovalState,
    pub stale_session_ids: Vec<String>,
    /// The driving of the session on the screen (M4), once the screen shows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driving: Option<PluginSessionDriving>,
}

/// Where the screen's commands for one session stand, and the turn the Router named as
/// running in it (`R46`, `R48`). The plugin shows the state in its status bar and counts
/// interrupt presses only against `running_turn_id`.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginSessionDriving {
    pub session_id: String,
    pub state: PluginDrivingState,
    /// The Router's own id for the running turn; absent while none runs or none is named yet
    /// (after a reconnect, until the observation names it again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_turn_id: Option<String>,
}

/// The screen's commands for one session, most pressing first (`R44`, `R46`, `R48`).
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginDrivingState {
    Idle,
    /// Commands on their way to the Router, not yet answered.
    Sending {
        count: u32,
    },
    /// Commands whose fate is unknown: never resent by themselves, asked about by id.
    MayHaveBeenSent {
        count: u32,
        message: String,
    },
    /// A stop sent for the running turn and not confirmed stopped.
    Stopping {
        message: String,
    },
    /// Prompts in the session's waiting list.
    Queued {
        count: u32,
    },
}

/// The plugin's stop for the turn it counted two presses against (`R46`): the shim refuses it
/// unless that turn is still the one the Router named as running.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginInterruptRequest {
    pub session_id: String,
    pub turn_id: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PluginInterruptResponse {
    /// The Router has the stop on record.
    StopRecorded,
    /// A stop for this turn is pending or its answer is unknown: no second stop was sent.
    Stopping { message: String },
    /// No stop was sent, or the Router refused it; the message says why.
    Refused { message: String },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginStaleEvent {
    pub session_id: String,
    pub reason: String,
    pub refresh_now: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PluginLoadKind {
    First,
    Older,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginWitnessBeginEvent {
    pub group_id: String,
    pub kind: PluginLoadKind,
    pub session_id: String,
    pub machine_id: String,
    pub consumer_id: String,
    pub link_id: String,
    pub attachment_id: String,
    pub history_id: String,
    pub generation: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginWitnessAckRequest {
    pub group_id: String,
    pub session_id: String,
    pub machine_id: String,
    pub consumer_id: String,
    pub link_id: String,
    pub attachment_id: String,
    pub history_id: String,
    pub generation: u64,
    pub accepted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Present only when this first-page load is the one the search plugin started to open a
    /// hit: it claims that one-shot search-open arm (`R22`, `R37`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_token: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginWitnessAckResponse {
    pub recorded: bool,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginWitnessCheckEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub marker_nonce: String,
    pub session_id: String,
    pub machine_id: String,
    pub consumer_id: String,
    pub link_id: String,
    pub attachment_id: String,
    pub history_id: String,
    pub generation: u64,
    pub range_start: String,
    pub range_end: String,
    pub expect_digest: String,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginWitnessAnswerRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub marker_nonce: String,
    pub session_id: String,
    pub machine_id: String,
    pub consumer_id: String,
    pub link_id: String,
    pub attachment_id: String,
    pub history_id: String,
    pub generation: u64,
    pub range_start: String,
    pub range_end: String,
    pub matched: bool,
    pub actual_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginWitnessAnswerResponse {
    pub accepted: bool,
}
