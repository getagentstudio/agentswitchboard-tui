//! Local Gateway page and search DTOs, bound to the adopted `mac-cutover/DEL-11` read contract
//! (`switchboard-session-calls` page, search and ending shapes at codex-router `1319cea2a`).
//!
//! The Gateway answers the screen in whole messages: each `MessageGroup` holds the unchanged
//! Router `Item`s of one message (one user item, one assistant group, or one session notice),
//! oldest first. Converting those items into OpenCode rows stays with the TUI shim.

use std::{borrow::Cow, fmt, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::{observation_records::RawRouterItem, session_contract::SessionRef};

/// Most whole messages an ordinary screen page may hold (`R35`).
pub const ORDINARY_PAGE_MESSAGE_LIMIT: u32 = 200;
/// Most whole messages the one-shot search-open first response may hold (`A16`).
pub const SEARCH_OPEN_MESSAGE_LIMIT: u32 = 600;
/// Most hits one search page may hold.
pub const SEARCH_HIT_LIMIT: u32 = 50;
/// Search words: 1 to 4096 UTF-8 bytes without NUL (adopted `SearchWords`).
pub const SEARCH_WORDS_MAX_BYTES: usize = 4096;

/// An exact unsigned position written as decimal text, like the adopted `IssuedPosition`
/// and `ItemOrder`, so a 64-bit value never loses precision in a JavaScript reader.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DecimalPosition(pub u64);

impl fmt::Display for DecimalPosition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for DecimalPosition {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let canonical = text == "0" || (!text.starts_with('0') && !text.is_empty());
        if !canonical || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("position must be canonical decimal digits");
        }
        text.parse::<u64>()
            .map(Self)
            .map_err(|_| "position exceeds 64 bits")
    }
}

impl Serialize for DecimalPosition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for DecimalPosition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(de::Error::custom)
    }
}

impl JsonSchema for DecimalPosition {
    fn schema_name() -> Cow<'static, str> {
        "DecimalPosition".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "maxLength": 20,
            "pattern": "^(0|[1-9][0-9]*)$"
        })
    }
}

/// The search words a reader sends: 1 to 4096 UTF-8 bytes without NUL.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SearchWords(String);

impl SearchWords {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SearchWords {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() || value.len() > SEARCH_WORDS_MAX_BYTES || value.contains('\0') {
            return Err("search words must be 1 to 4096 UTF-8 bytes without NUL");
        }
        Ok(Self(value))
    }
}

impl From<SearchWords> for String {
    fn from(value: SearchWords) -> Self {
        value.0
    }
}

impl JsonSchema for SearchWords {
    fn schema_name() -> Cow<'static, str> {
        "SearchWords".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "minLength": 1,
            "maxLength": SEARCH_WORDS_MAX_BYTES,
            "pattern": r"^[^\u0000]+$",
            "x-maxUtf8Bytes": SEARCH_WORDS_MAX_BYTES
        })
    }
}

/// A reader's exact place in a session (adopted `SessionPosition`): in a saved history that
/// outlives a Router restart, or in one in-memory run that does not.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SessionPosition {
    SavedHistory {
        history_id: String,
        event: DecimalPosition,
    },
    InMemoryRun {
        router_run_id: String,
        event: DecimalPosition,
    },
}

impl SessionPosition {
    pub fn event(&self) -> DecimalPosition {
        match self {
            Self::SavedHistory { event, .. } | Self::InMemoryRun { event, .. } => *event,
        }
    }
}

/// One item a search returned (adopted `SearchHitRef`): its history, stable id, fixed place,
/// and the saved event whose body matched.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchHitRef {
    pub history_id: String,
    pub item_id: String,
    pub place: DecimalPosition,
    pub revision: DecimalPosition,
}

/// Which slice of whole messages to read. `Newest`, `NewestThroughHit` and `Around` take a
/// fresh pin; `OlderThan` continues one.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PageSelector {
    /// The newest whole messages as of a fresh cut. Not the complete history.
    Newest,
    /// Whole messages strictly older than an exclusive place, under an existing pin.
    OlderThan {
        pin_id: String,
        before: DecimalPosition,
    },
    /// The hit's message with its nearest older and newer whole messages, as of a fresh cut.
    Around { hit: SearchHitRef },
    /// The search-open first response: every whole message from the newest down to and
    /// including the hit's message, as of a fresh cut, refused as too deep past the limit.
    NewestThroughHit { hit: SearchHitRef },
}

/// The screen's request for one page of whole messages.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadPageArguments {
    pub target: SessionRef,
    pub selector: PageSelector,
    /// The most whole messages the page may hold: 1..=200, or 1..=600 for `NewestThroughHit`.
    pub message_limit: u32,
    /// The most item bytes the page may hold; the Gateway applies its own lower bound.
    pub max_bytes: u32,
}

/// What lies past one edge of a page, under the same pin (adopted `PageEdge`).
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PageEdge {
    Exhausted,
    More { from: DecimalPosition },
}

/// For a page around a search hit: whether the hit's item changed since the search.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HitMatch {
    Unchanged,
    Changed,
}

/// One whole message: the unchanged Router items that make it, oldest first.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MessageGroup {
    pub items: Vec<RawRouterItem>,
}

/// One page of whole messages, all read as of one pinned event.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssembledPage {
    pub pin_id: String,
    /// The pinned event the page is read as of.
    pub as_of: SessionPosition,
    /// Whole messages in display order, oldest first.
    pub messages: Vec<MessageGroup>,
    pub older: PageEdge,
    pub newer: PageEdge,
    /// Present only for `Around` and `NewestThroughHit` pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit: Option<HitMatch>,
    /// For `NewestThroughHit`: how many whole messages from the newest the hit's message is
    /// (1 is the newest message), measured at `as_of`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_depth: Option<u32>,
}

/// Why an authorized reader must take a fresh cut instead of continuing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StartAgainReason {
    /// The page pin is no longer held (closed, evicted or replaced by a fresh cut).
    PinExpired,
    /// The session history the reader named was replaced.
    HistoryReplaced,
    /// Too many unloaded items changed under this pin; the range must be re-read fresh.
    RangeDirty,
    /// The in-memory run the reader's position belongs to has ended (the Router's own reason).
    RunRestarted,
    /// The session moved to another attachment generation (the Router's own reason).
    AttachmentChanged,
    /// The Router never issued the position the reader named in this history (the Router's
    /// own reason).
    PositionUnknown,
}

/// How a page request ended.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ReadPageReply {
    Ok {
        target: SessionRef,
        page: AssembledPage,
    },
    /// The first whole message does not fit the byte budget; nothing of it is sent.
    MessageTooLarge {
        target: SessionRef,
        /// At least this many bytes (adopted `ItemTooLarge.neededBytes`), saturating.
        needed_bytes: u32,
        limit_bytes: u32,
    },
    /// The hit's message lies deeper than the request's message limit.
    HitTooDeep { target: SessionRef, limit: u32 },
    /// The search hit's item was removed, or its history replaced, since the search.
    HitExpired { target: SessionRef },
    StartAgain {
        target: SessionRef,
        reason: StartAgainReason,
    },
}

/// Which sessions a search covers: every session of the attached endpoint the caller may read.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SearchScope {
    Workspace {
        endpoint: crate::session_contract::EndpointRef,
    },
}

/// The reader's search over the sessions it may read.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchArguments {
    pub scope: SearchScope,
    pub words: SearchWords,
    /// The most hits this page may hold: 1..=50.
    pub limit: u32,
}

/// Which searched field of the item matched. A tool's output is never searched.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchMatchedField {
    UserMessage,
    AssistantText,
    ToolRequest,
}

/// One hit, with how deep its message sat below the newest message at the search's cut.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchHit {
    pub target: SessionRef,
    pub hit: SearchHitRef,
    pub matched_field: SearchMatchedField,
    pub snippet: String,
    /// 1 is the newest whole message.
    pub depth_at_cut: u32,
    pub cut: SessionPosition,
}

/// How a search ended.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum SearchReply {
    Ok {
        hits: Vec<SearchHit>,
        /// More hits matched than this page holds.
        truncated: bool,
    },
}

/// Live Gateway counters for paging, search and the derived copy.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayCounters {
    pub page_requests_total: u64,
    pub source_reads_total: u64,
    pub source_cancels_total: u64,
    pub search_requests_total: u64,
    pub active_slots: u64,
    pub copy_bytes_current: u64,
    pub copy_bytes_peak: u64,
    pub unloaded_changes_current: u64,
    pub dirty_ranges_marked_total: u64,
    pub sessions_cached: u64,
}

/// The arguments of the counter query: none.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayStatsArguments {}
