use agentstudio_gateway_contract::session_read_wire::{
    ORDINARY_PAGE_MESSAGE_LIMIT, SEARCH_OPEN_MESSAGE_LIMIT,
};
pub const DEFAULT_MAX_RETAINED_MESSAGES: usize = 400;
/// Default ordinary page request size (matches opencode-store's 60-row window; <= 200).
pub const DEFAULT_PAGE_MESSAGE_LIMIT: u32 = 60;
/// Default per-page item byte budget (1280 KiB; well inside gateway ReadLimits::CANDIDATE
/// page_bytes = min(4 MiB, (RESPONSE_BYTES - 64 KiB) / 3) = 1,376,256 bytes at page_service.rs:39-57).
pub const DEFAULT_PAGE_MAX_BYTES: u32 = 1280 * 1024;
/// Default in-memory retained byte ceiling for one projected session window (4 MiB).
pub const DEFAULT_MAX_RETAINED_BYTES: usize = 4 * 1024 * 1024;
/// Default byte ceiling across all ephemeral LivePiece overlays for one session (256 KiB).
pub const DEFAULT_MAX_LIVE_PIECE_BYTES: usize = 256 * 1024;
/// Minimum allowed ephemeral live-piece byte ceiling (1 KiB).
pub const MIN_LIVE_PIECE_BYTES: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ProjectionLimitsError {
    #[error("max_retained_messages must be at least 1")]
    ZeroRetainedMessages,
    #[error("max_retained_bytes must be at least 1")]
    ZeroRetainedBytes,
    #[error("page_message_limit must be in 1..={ORDINARY_PAGE_MESSAGE_LIMIT}")]
    InvalidPageMessageLimit,
    #[error("page_message_limit ({page}) cannot exceed max_retained_messages ({retained})")]
    PageMessagesExceedRetained { page: u32, retained: usize },
    #[error("page_max_bytes must be at least 1 and cannot exceed max_retained_bytes")]
    InvalidPageMaxBytes,
    #[error("search_open_message_limit must be in 1..={SEARCH_OPEN_MESSAGE_LIMIT}")]
    InvalidSearchOpenLimit,
    #[error("max_live_piece_bytes must be at least {MIN_LIVE_PIECE_BYTES}")]
    LivePieceBudgetTooSmall,
}

/// Validated projection bounds (private fields prevent invalid states by construction).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProjectionLimits {
    max_retained_messages: usize,
    max_retained_bytes: usize,
    page_message_limit: u32,
    page_max_bytes: u32,
    search_open_message_limit: u32,
    max_live_piece_bytes: usize,
}

impl ProjectionLimits {
    pub fn new(
        max_retained_messages: usize,
        max_retained_bytes: usize,
        page_message_limit: u32,
        page_max_bytes: u32,
        search_open_message_limit: u32,
        max_live_piece_bytes: usize,
    ) -> Result<Self, ProjectionLimitsError> {
        if max_retained_messages == 0 {
            return Err(ProjectionLimitsError::ZeroRetainedMessages);
        }
        if max_retained_bytes == 0 {
            return Err(ProjectionLimitsError::ZeroRetainedBytes);
        }
        if !(1..=ORDINARY_PAGE_MESSAGE_LIMIT).contains(&page_message_limit) {
            return Err(ProjectionLimitsError::InvalidPageMessageLimit);
        }
        if usize::try_from(page_message_limit)
            .ok()
            .is_none_or(|n| n > max_retained_messages)
        {
            return Err(ProjectionLimitsError::PageMessagesExceedRetained {
                page: page_message_limit,
                retained: max_retained_messages,
            });
        }
        if page_max_bytes == 0
            || usize::try_from(page_max_bytes)
                .ok()
                .is_none_or(|n| n > max_retained_bytes)
        {
            return Err(ProjectionLimitsError::InvalidPageMaxBytes);
        }
        if !(1..=SEARCH_OPEN_MESSAGE_LIMIT).contains(&search_open_message_limit) {
            return Err(ProjectionLimitsError::InvalidSearchOpenLimit);
        }
        if max_live_piece_bytes < MIN_LIVE_PIECE_BYTES {
            return Err(ProjectionLimitsError::LivePieceBudgetTooSmall);
        }
        Ok(Self {
            max_retained_messages,
            max_retained_bytes,
            page_message_limit,
            page_max_bytes,
            search_open_message_limit,
            max_live_piece_bytes,
        })
    }

    pub const fn max_retained_messages(&self) -> usize {
        self.max_retained_messages
    }
    pub const fn max_retained_bytes(&self) -> usize {
        self.max_retained_bytes
    }
    pub const fn page_message_limit(&self) -> u32 {
        self.page_message_limit
    }
    pub const fn page_max_bytes(&self) -> u32 {
        self.page_max_bytes
    }
    pub const fn search_open_message_limit(&self) -> u32 {
        self.search_open_message_limit
    }
    pub const fn max_live_piece_bytes(&self) -> usize {
        self.max_live_piece_bytes
    }
}

impl Default for ProjectionLimits {
    fn default() -> Self {
        Self {
            max_retained_messages: DEFAULT_MAX_RETAINED_MESSAGES,
            max_retained_bytes: DEFAULT_MAX_RETAINED_BYTES,
            page_message_limit: DEFAULT_PAGE_MESSAGE_LIMIT,
            page_max_bytes: DEFAULT_PAGE_MAX_BYTES,
            search_open_message_limit: SEARCH_OPEN_MESSAGE_LIMIT,
            max_live_piece_bytes: DEFAULT_MAX_LIVE_PIECE_BYTES,
        }
    }
}

#[cfg(test)]
#[path = "projection_limits_test.rs"]
mod tests;
