//! Portable, bounded transcript projection for one gateway attachment.
mod chat_title;
pub use chat_title::{ChatTitle, NameSource, title_line};
mod chat_state;
pub use chat_state::{Availability, AvailabilityEvent, ChatState, ChatTurn, ExecutionOutcome};
mod item_decoder;
mod live_parts;
mod pending_page;
mod projected_item;
mod projection_events;
mod projection_limits;
mod retained_window;
pub mod router_reason_words;
mod sanitized_text;
mod session_projection;
mod tool_activity;
mod tool_input;
mod tool_projection;
pub use tool_activity::ToolActivity;

pub use projected_item::{
    HistoryScope, MessageIdentity, ProjectedBoundedText, ProjectedChangeKind, ProjectedFileChange,
    ProjectedFileDiff, ProjectedFileLocation, ProjectedItem, ProjectedMessage, ProjectedPlanEntry,
    ProjectedToolAction, ProjectedToolCall, ProjectedToolState, SeenSpan, UnsupportedRole,
};
pub use projection_events::{
    EphemeralLivePart, ObservationDelta, OlderEdge, PageSelectorKind, PageTicket, ProjectionNotice,
    PublishError, RetainedWindowSummary, StreamEndAction, WindowDelta,
};
pub use projection_limits::{
    DEFAULT_MAX_LIVE_PIECE_BYTES, DEFAULT_MAX_RETAINED_BYTES, DEFAULT_MAX_RETAINED_MESSAGES,
    DEFAULT_PAGE_MAX_BYTES, DEFAULT_PAGE_MESSAGE_LIMIT, MIN_LIVE_PIECE_BYTES, ProjectionLimits,
    ProjectionLimitsError,
};
pub use sanitized_text::SanitizedText;
pub use session_projection::SessionProjection;
/// Named by the projected items above.
pub use switchboard_session_payloads::{PlanEntryState, SearchOver, ToolKind};
pub use tool_input::{ProjectedInputValue, ProjectedToolInput, approval_input_members};

#[cfg(test)]
#[path = "projection_fixtures_test.rs"]
mod fixtures;

#[cfg(test)]
#[path = "window_history_test.rs"]
mod window_history;

#[cfg(test)]
#[path = "window_oracle_test.rs"]
mod window_oracle;
