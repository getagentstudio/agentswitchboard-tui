use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::value::RawValue;

use crate::closed_kind::deserialize_closed_kind;

#[derive(Debug)]
pub struct RawRouterItem(Box<RawValue>);

impl RawRouterItem {
    /// Wrap a raw JSON item while stripping inter-token whitespace (such as pretty-printed
    /// newlines) so single-line SSE `data:` frames never break, while preserving every
    /// string escape, key order, and numeric token byte-for-byte (R4, R5).
    pub fn from_raw(raw: Box<RawValue>) -> Self {
        let compact = strip_json_whitespace(raw.get());
        match RawValue::from_string(compact) {
            Ok(compacted) => Self(compacted),
            Err(_) => Self(raw),
        }
    }

    pub fn as_str(&self) -> &str {
        self.0.get()
    }

    pub fn byte_len(&self) -> usize {
        self.0.get().len()
    }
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

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EndReason {
    Completed,
    Cancelled,
    Closed,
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
