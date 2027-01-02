use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::value::RawValue;

use crate::closed_kind::deserialize_closed_kind;

/// Opts an observation stream into extended waiting states and reasons.
pub const WAITING_HEADER: &str = "agentstudio-waiting-details";

/// Readers opting in understand turn baselines and approval hints.
pub const TURN_EVENTS_HEADER: &str = "agentstudio-turn-events";

#[derive(Debug)]
pub struct RawRouterItem(Box<RawValue>);

impl RawRouterItem {
    /// Wrap a raw JSON item while stripping inter-token whitespace (such as pretty-printed
    /// newlines) so single-line SSE `data:` frames never break, while preserving every
    /// string escape, key order, and numeric token byte-for-byte (R4, R5).
    pub fn from_raw(raw: Box<RawValue>) -> Self {
        Self(compact_raw(raw))
    }

    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    pub fn byte_len(&self) -> usize {
        self.0.get().len()
    }
}

/// One Router follow frame as the Router wrote it, never opened by the gateway (R5): an
/// unsaved piece of live text (`openText`, `textAddition`) or a `baseline`. Whitespace
/// between tokens is stripped exactly as for [`RawRouterItem`].
#[derive(Debug)]
pub struct RawRouterFollowFrame(Box<RawValue>);

impl RawRouterFollowFrame {
    pub fn from_raw(raw: Box<RawValue>) -> Self {
        Self(compact_raw(raw))
    }

    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    pub fn byte_len(&self) -> usize {
        self.0.get().len()
    }
}

impl Clone for RawRouterFollowFrame {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl PartialEq for RawRouterFollowFrame {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

impl Eq for RawRouterFollowFrame {}

impl Serialize for RawRouterFollowFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RawRouterFollowFrame {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Box::<RawValue>::deserialize(deserializer).map(Self)
    }
}

impl JsonSchema for RawRouterFollowFrame {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("RouterPublishedFollowFrame")
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "x-router-contract-ref": "FollowFrame"
        })
    }
}

/// The raw value without whitespace between tokens, or the value as given if that fails.
fn compact_raw(raw: Box<RawValue>) -> Box<RawValue> {
    let compact = strip_json_whitespace(raw.get());
    RawValue::from_string(compact).unwrap_or(raw)
}

fn strip_json_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;
    for ch in input.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if !ch.is_ascii_whitespace() {
            out.push(ch);
        }
    }
    out
}

impl Clone for RawRouterItem {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl PartialEq for RawRouterItem {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

impl Eq for RawRouterItem {}

impl Serialize for RawRouterItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RawRouterItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Box::<RawValue>::deserialize(deserializer).map(Self)
    }
}

impl JsonSchema for RawRouterItem {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("RouterPublishedItem")
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "x-router-contract-ref": "Item"
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    pub epoch: u64,
    pub sequence: u64,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderedRecord {
    pub sequence: u64,
    pub event: TranscriptEvent,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TranscriptEvent {
    /// At this cut, absence means idle. No receipt implies a turn ended.
    TurnBaseline {
        open_turn_id: Option<String>,
    },
    /// Re-read this session’s authorized waiting list.
    ApprovalsChanged,
    AccountStateChanged {
        payload: Box<crate::session_commands_ext_wire::AccountStateChangedPayload>,
    },
    ReceiptStep,
    TitleChanged {
        title: String,
    },
    QueueSnapshot {
        entries: Vec<WaitingPromptSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unreadable_waiting: Option<std::num::NonZeroU32>,
        paused: Option<QueuePauseReason>,
    },
    TurnActivity {
        turn_id: String,
        activity: TurnActivity,
    },
    TurnStarted {
        turn_id: String,
        input_id: String,
    },
    TurnEnded {
        turn_id: String,
        outcome: TurnOutcome,
    },
    ItemStarted {
        item: TranscriptItem,
    },
    ItemUpdated {
        item: TranscriptItem,
    },
    ItemCompleted {
        item_id: String,
    },
    ResyncRequired {
        replay_epoch: u64,
    },
    SessionItem {
        item: RawRouterItem,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum TurnOutcome {
    Ended {
        stop_reason: StopReason,
        local_cause: Option<LocalCause>,
    },
    Lost {
        reason: TurnLostReason,
    },
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Unknown(String),
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum LocalCause {
    OutputOverflow,
    Other(String),
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum TurnLostReason {
    ProviderRetired,
    ProviderTurnFailed,
    EndNotObservable,
}

#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranscriptItem {
    pub item_id: String,
    pub kind: TranscriptItemKind,
    pub text: Option<String>,
}

#[derive(Clone, Copy, Debug, JsonSchema, Serialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum TranscriptItemKind {
    UserMessage,
    AgentMessage,
    Notice,
}

impl<'de> Deserialize<'de> for TranscriptItemKind {
    fn deserialize<Input>(input: Input) -> Result<Self, Input::Error>
    where
        Input: Deserializer<'de>,
    {
        match deserialize_closed_kind(input)?.as_str() {
            "userMessage" => Ok(Self::UserMessage),
            "agentMessage" => Ok(Self::AgentMessage),
            "notice" => Ok(Self::Notice),
            unknown => Err(de::Error::unknown_variant(
                unknown,
                &["userMessage", "agentMessage", "notice"],
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GapReason {
    Lag,
    Epoch,
    EventTooLarge,
}

/// Why an observation ended. The last five are a live follow's honest endings (R6, R15,
/// R54): each says something different about what the screen holds, so none stands in
/// for another.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    Completed,
    Cancelled,
    Closed,
    /// The Router cut the follow off (it fell behind, or could not answer for now). What
    /// the screen holds stays good; a new observation carries on from it.
    Continue,
    /// What the screen holds can no longer be continued (a replaced history, a restarted
    /// run, a moved attachment or an unknown position): read the session again from its
    /// newest page.
    StartAgain,
    /// The session's follow is over.
    Stop,
    /// The reader is no longer admitted to the session (a pushed revocation, R54). Nothing
    /// else about the session is said.
    NotAdmitted,
    /// The link to the session's Mac was lost. Nothing was said about the session (R15).
    Lost,
}

#[derive(Debug)]
pub enum SessionObservation {
    History {
        cursor: Cursor,
        record: OrderedRecord,
    },
    SnapshotEnd(Cursor),
    Live {
        cursor: Cursor,
        record: OrderedRecord,
    },
    /// An unsaved piece of live text, after the live records before it and before the ones
    /// after it (R7). It is not a position: it never moves the cursor, and the next saved
    /// body of its item supersedes it.
    LivePiece {
        frame: RawRouterFollowFrame,
    },
    Gap {
        cursor: Cursor,
        reason: GapReason,
    },
    Ended(EndReason),
    Result {
        epoch: u64,
        reason: ResultReason,
        records: Vec<OrderedRecord>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResultReason {
    DeadlineReached,
    ResultLimitReached,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitingPromptSummary {
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub version: std::num::NonZeroU32,
    pub order: std::num::NonZeroU32,
    pub state: WaitingPromptState,
    pub preview: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum WaitingPromptState {
    Queued,
    Paused,
    CannotBeSent,
    MayHaveBeenSent,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum QueuePauseReason {
    Restart,
    UserInterrupt,
    AuthorityUnavailable,
    /// The Router read contract exposes only the paused state.
    Unspecified,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum TurnActivity {
    Running,
    Ended,
}
