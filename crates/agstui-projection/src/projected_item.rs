use crate::{ProjectedToolInput, SanitizedText};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
use switchboard_session_payloads::{
    LargeBodyRef, PlanEntryPriority, PlanEntryState, SearchOver, ToolKind, UsageReading,
};
/// Sanitized projection of `switchboard_session_payloads::BoundedText` preserving truncation
/// metadata (`cut` and `full_bytes`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedBoundedText {
    pub text: SanitizedText,
    pub cut: bool,
    pub full_bytes: Option<u64>,
}

/// History scope derived from `SessionPosition` so saved histories and in-memory runs
/// never collide on item or group identifiers.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum HistoryScope {
    SavedHistory(String),
    InMemoryRun(String),
}

/// Tagged, history-scoped message identity mirroring `router_item_view.rs:67-90`:
/// - `User` items and standalone `Session` items use `MessageIdentity::Item`
/// - `Assistant` items use `MessageIdentity::AssistantGroup`
/// - `SessionBody::Usage` attaches to the preceding `AssistantGroup` in the same
///   `MessageGroup` (or stands as `Item` if alone in a group).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum MessageIdentity {
    Item {
        scope: HistoryScope,
        item_id: String,
    },
    AssistantGroup {
        scope: HistoryScope,
        group_id: String,
    },
}

/// One projected whole message group in display order (oldest first).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedMessage {
    pub identity: MessageIdentity,
    /// The reported turn, when the non-usage items agree.
    pub turn_id: Option<String>,
    /// Stable display key formatted canonically from `identity` (e.g. `saved:<h>:item:<id>`
    /// or `saved:<h>:group:<id>`).
    pub stable_id: String,
    /// Numeric position of the message's FIRST actual item (`item.order.get()`), matching
    /// `message_assembler.rs:379-390`. Strictly ascending across the retained window.
    pub position: DecimalPosition,
    /// Sum of raw wire item byte lengths for items in this message (deterministic byte accounting).
    pub estimated_bytes: usize,
    /// When the Router first saw this message's earliest and latest items, leaving out usage
    /// readings, which report on an answer rather than add to it. `None` when no item reported
    /// a time (future item shapes may omit it).
    pub seen_at_ms: Option<SeenSpan>,
    pub items: Vec<ProjectedItem>,
}

/// Router first-seen times (Unix ms) of a message's items, as reported. A saved item may report
/// `0` when its history predates the field; consumers choose how to display such values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SeenSpan {
    pub earliest: u64,
    pub latest: u64,
}

impl SeenSpan {
    /// Widen `span` to cover one more item's first-seen time.
    pub(crate) fn include(span: &mut Option<Self>, at: Option<u64>) {
        let Some(at) = at else { return };
        *span = Some(span.map_or(
            Self {
                earliest: at,
                latest: at,
            },
            |s| Self {
                earliest: s.earliest.min(at),
                latest: s.latest.max(at),
            },
        ));
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UnsupportedRole {
    Assistant,
    Session,
    /// Future Router body kind or item shape whose minimal `ItemHead` (`id`, `order`, `body.kind`)
    /// is valid, degraded per-item without making the entire page unreadable (`router_item_view.rs:86`).
    Unknown(SanitizedText),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedPlanEntry {
    pub text: SanitizedText,
    pub state: PlanEntryState,
    pub priority: Option<PlanEntryPriority>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedToolCall {
    pub item_id: String,
    pub source_name: Option<ProjectedBoundedText>,
    pub kind: ToolKind,
    pub title: Option<ProjectedBoundedText>,
    pub action: ProjectedToolAction,
    pub state: ProjectedToolState,
    pub locations: Vec<ProjectedFileLocation>,
    pub omitted_locations: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedFileLocation {
    pub path: ProjectedBoundedText,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedToolAction {
    NotReported,
    Shell {
        command: ProjectedBoundedText,
        folder: Option<ProjectedBoundedText>,
    },
    FileChange {
        changes: Vec<ProjectedFileChange>,
        omitted_changes: Option<u64>,
    },
    FileRead {
        path: SanitizedText,
        first_line: Option<u32>,
        line_count: Option<u32>,
    },
    Search {
        query: SanitizedText,
        over: SearchOver,
    },
    Fetch {
        url: SanitizedText,
    },
    SubAgent {
        description: Option<SanitizedText>,
        child_session_id: Option<String>,
    },
    Other {
        input: ProjectedToolInput,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectedFileChange {
    pub path: ProjectedBoundedText,
    pub kind: ProjectedChangeKind,
    pub diff: ProjectedFileDiff,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedChangeKind {
    Added,
    Changed,
    Removed,
    Moved { from: SanitizedText },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedFileDiff {
    NotReported,
    /// The file's text before and after. `old` is `None` when the agent did not report it.
    Texts {
        old: Option<SanitizedText>,
        new: SanitizedText,
    },
    UnifiedPatch {
        patch: SanitizedText,
    },
    /// The diff did not fit the item; only its full size is kept.
    Cut {
        bytes: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedToolState {
    Pending,
    Running {
        output_so_far: Option<ProjectedBoundedText>,
    },
    Completed {
        output: Option<ProjectedBoundedText>,
        exit_code: Option<i32>,
    },
    Failed {
        output: Option<ProjectedBoundedText>,
        exit_code: Option<i32>,
        message: Option<ProjectedBoundedText>,
    },
    Declined {
        message: Option<ProjectedBoundedText>,
    },
}

/// Complete typed projection of every `switchboard_session_payloads::ItemBody` variant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectedItem {
    UserMessage {
        item_id: String,
        text: ProjectedBoundedText,
        sender: SanitizedText,
        display_alias: Option<SanitizedText>,
        body_ref: Option<LargeBodyRef>,
    },
    AssistantMessage {
        item_id: String,
        text: ProjectedBoundedText,
    },
    AssistantThinking {
        item_id: String,
        text: ProjectedBoundedText,
    },
    ToolCall(Box<ProjectedToolCall>),
    Plan {
        item_id: String,
        entries: Vec<ProjectedPlanEntry>,
    },
    SessionNotice {
        item_id: String,
        text: SanitizedText,
    },
    SettingChange {
        item_id: String,
        text: SanitizedText,
    },
    Usage {
        item_id: String,
        turn_id: Option<String>,
        /// One typed reading, or a provider context snapshot and its optional cost.
        /// An unreadable snapshot keeps its wire identity without reporting zero.
        readings: Vec<UsageReading>,
    },
    OversizedNotice {
        item_id: String,
        original_kind: SanitizedText,
        full_bytes: u64,
    },
    Unsupported {
        item_id: String,
        role: UnsupportedRole,
        source_kind: SanitizedText,
        text: Option<SanitizedText>,
    },
}
impl ProjectedItem {
    pub fn item_id(&self) -> &str {
        match self {
            Self::UserMessage { item_id, .. }
            | Self::AssistantMessage { item_id, .. }
            | Self::AssistantThinking { item_id, .. }
            | Self::Plan { item_id, .. }
            | Self::SessionNotice { item_id, .. }
            | Self::SettingChange { item_id, .. }
            | Self::Usage { item_id, .. }
            | Self::OversizedNotice { item_id, .. }
            | Self::Unsupported { item_id, .. } => item_id,
            Self::ToolCall(call) => &call.item_id,
        }
    }
}
impl MessageIdentity {
    pub(crate) fn stable_id(&self) -> String {
        let (scope, kind, id) = match self {
            Self::Item { scope, item_id } => (scope, "item", item_id),
            Self::AssistantGroup { scope, group_id } => (scope, "group", group_id),
        };
        let (source, key) = match scope {
            HistoryScope::SavedHistory(h) => ("saved", h),
            HistoryScope::InMemoryRun(r) => ("run", r),
        };
        // Escape separators in the variable scope so a suffix cannot impersonate another history.
        let key = key.replace('%', "%25").replace(':', "%3A");
        format!("{source}:{key}:{kind}:{id}")
    }
}
