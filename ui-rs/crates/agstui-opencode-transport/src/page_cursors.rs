//! What a page request asks for, and the cursors a session has handed out for its edges.
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, ORDINARY_PAGE_MESSAGE_LIMIT,
};
use std::collections::VecDeque;
use url::Url;

// OpenCode retains at most CUT_LIMIT edges for a session.
const MAX_CURSORS: usize = 64;

/// The page a `session.message.list` request names.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum PageQuery {
    /// The newest messages, newest first.
    Newest,
    /// The first messages of the session, oldest first (`order=asc`).
    Oldest { limit: usize },
    /// On from an edge handed out earlier, in that edge's own order.
    Cursor { token: String, limit: usize },
}

impl PageQuery {
    pub fn from_url(url: &Url) -> Self {
        let value = |name: &str| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        };
        let most = usize::try_from(ORDINARY_PAGE_MESSAGE_LIMIT).unwrap_or(usize::MAX);
        let limit = value("limit")
            .and_then(|limit| limit.parse::<usize>().ok())
            .map_or(most, |limit| limit.clamp(1, most));
        match value("cursor") {
            Some(token) => Self::Cursor { token, limit },
            None if value("order").as_deref() == Some("asc") => Self::Oldest { limit },
            None => Self::Newest,
        }
    }
}

/// What lies past an edge, and in which order its page lists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageEdge {
    /// Older messages, newest first.
    OlderThan(DecimalPosition),
    /// Older messages, oldest first.
    OlderThanAscending(DecimalPosition),
    /// Newer messages, oldest first.
    NewerThanAscending(DecimalPosition),
    /// The live tail: a short page makes OpenCode request a fresh head.
    LiveTail,
}

#[derive(Default)]
pub(crate) struct PageCursors {
    /// Past the oldest message loaded, when older ones remain. The store has it only once a
    /// page carried it, and only then does it take a place among the edges kept.
    next: Option<(String, DecimalPosition)>,
    older: VecDeque<(String, PageEdge)>,
    newer: VecDeque<(String, PageEdge)>,
}

impl PageCursors {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn set_next(&mut self, edge: Option<(String, DecimalPosition)>) {
        self.next = edge;
    }

    pub fn issue_next(&mut self) -> Option<String> {
        let (token, before) = self.next.clone()?;
        Some(self.issue(token, PageEdge::OlderThan(before)))
    }

    pub fn issue(&mut self, token: String, edge: PageEdge) -> String {
        let issued = match edge {
            PageEdge::OlderThan(_) | PageEdge::OlderThanAscending(_) => &mut self.older,
            PageEdge::NewerThanAscending(_) | PageEdge::LiveTail => &mut self.newer,
        };
        if issued.iter().any(|(kept, _)| *kept == token) {
            return token;
        }
        if issued.len() == MAX_CURSORS {
            issued.pop_front();
        }
        issued.push_back((token.clone(), edge));
        token
    }

    pub fn edge(&self, token: &str) -> Option<PageEdge> {
        self.older
            .iter()
            .chain(&self.newer)
            .find_map(|(issued, edge)| (issued == token).then_some(*edge))
    }
}

#[cfg(test)]
#[path = "page_cursors_test.rs"]
mod tests;
