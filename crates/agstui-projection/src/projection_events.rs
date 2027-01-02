use crate::SanitizedText;
use agentstudio_gateway_contract::{
    observation_records::{Cursor, EndReason, TurnOutcome},
    session_contract::SessionRef,
    session_read_wire::{DecimalPosition, HitMatch, SessionPosition, StartAgainReason},
};
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PageSelectorKind {
    Newest,
    OlderThan,
    Around,
    NewestThroughHit,
}

/// Monotonic publication-barrier token binding one in-flight read request to its
/// attachment generation (`open_id`, caller-supplied nonzero monotonic), window cut `epoch`,
/// `sequence`, selector kind, and requested pin (when `OlderThan`).
/// Reopening the same `SessionRef` increments `open_id` so tickets from a prior open can
/// never collide with the new projection.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PageTicket {
    pub open_id: u64,
    pub epoch: u64,
    pub sequence: u64,
    pub selector_kind: PageSelectorKind,
    pub requested_pin: Option<String>,
}
/// Ephemeral cursorless live-text overlay (`LivePiece` from `FollowFrame::OpenText` /
/// `FollowFrame::TextAddition`), cleared on saved item update, `Gap`, `Ended`, `refresh_newest`,
/// or `detach`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EphemeralLivePart {
    pub item_id: String,
    pub part_id: String,
    pub part_revision: u32,
    pub text: SanitizedText,
    pub raw_byte_len: usize,
    pub cut: bool,
    pub full_bytes: Option<u64>,
}

/// Local window older-edge state (never fabricates a gateway `PageEdge`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OlderEdge {
    Exhausted,
    /// Continuable via `request_older()` under the active gateway pin (valid after `Newest`,
    /// `NewestThroughHit`, or `OlderThan`, PROVIDED live-tail appends have not evicted the
    /// oldest message from this window).
    PinnedMore {
        pin_id: String,
        before: DecimalPosition,
    },
    /// Older messages exist past an `Around` page, which does NOT cache a pin in gateway
    /// `page_service.rs:180-190` / `copy_cache.rs:244-276`. `request_older()` returns `None`;
    /// the caller must take a fresh cut (`refresh_newest` or a new `Around` hit).
    UnpinnedAround {
        from: DecimalPosition,
    },
    /// Live-tail appends evicted one or more oldest messages from the retained window,
    /// invalidating exact `before == pin.loaded_oldest_place` continuity (`copy_cache.rs:261`).
    /// `request_older()` returns `None` so history can NEVER be silently skipped; scrolling
    /// older requires taking a fresh cut (`refresh_newest` or `request_around`).
    LiveEvicted {
        oldest_retained: DecimalPosition,
    },
    /// An `OlderThan` call hit `MessageTooLarge`; `request_older()` returns `None` until a
    /// fresh cut so retries do not loop forever.
    BlockedTooLarge {
        needed_bytes: u32,
        limit_bytes: u32,
    },
}

/// Summary of the currently retained window for callers (`agstui-opencode-transport`, iOS).
/// Note: In `DEL-4b`, `opencode-store`'s `LoadMore { keep }` protects ONLY visible viewport
/// rows, NOT this entire 400-row `RetainedWindowSummary`!
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetainedWindowSummary {
    pub oldest_id: String,
    pub newest_id: String,
    pub message_count: usize,
    pub retained_bytes: usize,
    pub newer_trimmed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProjectionNotice {
    MessageTooLarge { needed_bytes: u32, limit_bytes: u32 },
    HitTooDeep { limit: u32 },
    HitExpired,
    StartAgain { reason: StartAgainReason },
    TransportFailed { cause: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WindowDelta {
    /// Fresh cut (`Newest` / `Around` / `NewestThroughHit`) replaced the window atomically.
    Replaced {
        as_of: SessionPosition,
        retained: Option<RetainedWindowSummary>,
        evicted_newest_count: usize,
        hit_match: Option<HitMatch>,
        hit_depth: Option<u32>,
    },
    /// Older page prepended and trimmed from the newest edge if over message/byte caps.
    PrependedOlder {
        added_count: usize,
        evicted_newest_count: usize,
        retained: Option<RetainedWindowSummary>,
    },
    /// Non-fatal protocol boundary or transport failure surfaced without corrupting state.
    Notice(ProjectionNotice),
    /// Stale ticket (superseded by a newer cut, cancelled, or wrong open_id/epoch) dropped.
    IgnoredStale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamEndAction {
    /// Retain window and resume follow from last applied cursor (`EndReason::Continue`).
    ReconnectFromCursor,
    /// Clear pin/overlays and call `refresh_newest()` (`EndReason::StartAgain`).
    ReloadNewest,
    /// All transcript buffers & overlays were dropped immediately (`EndReason::NotAdmitted`, R54).
    RevokedCleared,
    /// Link dropped; retain saved messages, clear running turn & overlays (`EndReason::Lost`).
    LinkLost,
    /// Follow stopped cleanly (`Completed | Cancelled | Closed | Stop`).
    Stopped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ObservationDelta {
    ApprovalsChanged,
    AccountStateChanged,
    TitleChanged,
    QueueChanged,
    /// Saved item inserted or updated in-place in the retained window.
    ItemApplied {
        /// A usage report changes metadata only, even during a streaming answer.
        usage_only: bool,
        message_stable_id: String,
        evicted_oldest_count: usize,
        retained: Option<RetainedWindowSummary>,
    },
    /// Live activity arrived while `newer_trimmed == true`; older scroll window kept intact.
    UnseenNewerActivity,
    /// Ephemeral cursorless live text updated.
    LivePieceUpdated {
        item_id: String,
        part_id: String,
    },
    /// Running turn state updated from `TurnStarted` / `TurnEnded`. `ended_outcome` is set only
    /// when a `TurnEnded` record ended it; `TurnActivity::Ended` reports no outcome.
    RunningTurnChanged {
        running_turn_id: Option<String>,
        ended_outcome: Option<TurnOutcome>,
    },
    /// Snapshot end cursor reached.
    SnapshotEnded {
        cursor: Cursor,
    },
    /// Gap or `ResyncRequired` or desynchronized live-piece offset; caller should `refresh_newest()`.
    NeedsFreshCut {
        reason: &'static str,
    },
    /// Follow stream ended with an honest `EndReason` disposition.
    StreamEnded {
        reason: EndReason,
        action: StreamEndAction,
    },
    /// Observation ignored (stale `open_id`, already revoked, or non-transcript notice).
    Ignored,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PublishError {
    #[error("reply target {actual:?} does not match projected session {expected:?}")]
    TargetMismatch {
        expected: Box<SessionRef>,
        actual: Box<SessionRef>,
    },
    #[error("page or observation violated wire schema or ordering invariants: {0}")]
    InvalidPage(&'static str),
}
