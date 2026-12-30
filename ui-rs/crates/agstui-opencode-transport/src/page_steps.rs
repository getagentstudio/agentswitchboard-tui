//! What a page request works toward, and the next step that brings it there: an answer
//! from the messages loaded, or one more read.
use crate::{
    attached_session::{Attachment, window_rows},
    opencode_route_table::json_response,
    page_cursors::PageEdge,
    page_in_flight::{PagePurpose, PageRequest},
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, ReadPageReply};
use agstui_projection::{OlderEdge, PageSelectorKind, PageTicket, ProjectionNotice, WindowDelta};
use serde_json::{Value, json};

use agstui_driving_core::transcript_paging::{
    PagingFailure, TranscriptPagingEffect as Effect, TranscriptPagingEvent as Event,
    TranscriptPagingState as Paging,
};
use agstui_projection::router_reason_words as words;

/// What a page request is after. Every read it needs works toward this.
pub(crate) enum PageGoal {
    /// The newest page, whole.
    Newest,
    /// The messages before a boundary the store holds.
    Before {
        token: String,
        before: DecimalPosition,
    },
    /// Saved messages that a refused jump kept from the live screen.
    MissedMessages,
}

/// A page request under way: its goal, and the reads it may still take.
pub(crate) struct PageJob {
    pub goal: PageGoal,
    paging: Paging,
}

impl PageJob {
    pub(crate) fn new(goal: PageGoal) -> Self {
        Self {
            goal,
            paging: Paging::Idle,
        }
    }
    pub(crate) fn missed_messages() -> Self {
        Self::new(PageGoal::MissedMessages)
    }

    pub(crate) fn replacing_history(&self) -> bool {
        matches!(self.paging, Paging::ReplacingHistory { .. })
    }

    pub(crate) fn replacement_published(
        &mut self,
        a: &mut Attachment,
        ticket: &PageTicket,
    ) -> Result<PageStep, Response> {
        // Only the new head's pin survives. An old boundary has no meaning
        // here, even if the new history happens to reuse the same numbers.
        a.cursors.clear();
        a.forget_first_page();
        a.record_older_edge(ticket);
        a.started_live_messages.clear();
        let rows = if matches!(self.goal, PageGoal::Newest) {
            a.rows(|_, _| true)
        } else {
            Vec::new()
        };
        self.perform(a, Event::ReplacementPublished, rows)
    }

    pub(crate) fn answer_edge(
        &mut self,
        a: &mut Attachment,
        token: &str,
        limit: usize,
    ) -> Result<PageStep, Response> {
        let stale = || page_failure(PagingFailure::SessionChanged);
        let edge = a.cursors.edge(token).ok_or_else(stale)?;
        let window = a
            .first_window
            .as_ref()
            .map_or(&a.projection, |first| &first.messages);
        let messages = window.messages();
        Ok(PageStep::Ready(match edge {
            PageEdge::LiveTail => a.live_tail_page(),
            // OpenCode can keep a prefix across a head refresh. Only the
            // boundary survives. Every read must use the gateway's current pin.
            PageEdge::OlderThan(before) => {
                a.abandon_jump();
                self.goal = PageGoal::Before {
                    token: token.to_owned(),
                    before,
                };
                return self.next_step(a);
            }
            PageEdge::OlderThanAscending(before) => {
                let end = messages.partition_point(|message| message.position < before);
                if end == 0 {
                    return Err(stale());
                }
                a.ascending_page(end.saturating_sub(limit), limit.min(end))
            }
            PageEdge::NewerThanAscending(after) => {
                let start = messages.partition_point(|message| message.position <= after);
                // The window moved past this edge, so what follows it is not known here.
                if start == 0 {
                    a.live_tail_page()
                } else {
                    a.ascending_page(start, limit)
                }
            }
        }))
    }

    pub(crate) fn start_newest(&mut self) -> Result<(), Response> {
        match self.paging.advance(Event::RequestNewest) {
            Some(Effect::SendNewest) => Ok(()),
            _ => Err(page_failure(PagingFailure::InvalidPage)),
        }
    }

    pub(crate) fn failed(&mut self, event: Event) -> Response {
        match self.paging.advance(event) {
            Some(Effect::RespondFailure(reason)) => page_failure(reason),
            _ => page_failure(PagingFailure::InvalidPage),
        }
    }

    pub(crate) fn refused(
        &mut self,
        a: &mut Attachment,
        refusal: PageRefusal,
    ) -> Result<PageStep, Response> {
        let event = match refusal {
            PageRefusal::Notice(ProjectionNotice::StartAgain { reason }) => {
                Event::StartAgain(reason)
            }
            PageRefusal::Notice(ProjectionNotice::MessageTooLarge { .. }) => {
                Event::MessageTooLarge { is_newest: false }
            }
            PageRefusal::Superseded => Event::Superseded,
            PageRefusal::Invalid | PageRefusal::Notice(_) => Event::InvalidPage,
        };
        self.perform(a, event, Vec::new())
    }

    /// Re-evaluate the boundary after every publication, including a concurrent reader's.
    pub(crate) fn next_step(&mut self, a: &mut Attachment) -> Result<PageStep, Response> {
        if a.projection.newest_too_large() {
            let event = if self.paging == Paging::Idle {
                Event::RequestOlder {
                    needs_fresh_cut: false,
                    exhausted: false,
                    blocked_too_large: true,
                }
            } else {
                Event::MessageTooLarge { is_newest: true }
            };
            return self.perform(a, event, Vec::new());
        }
        let stale = a.projection.needs_fresh_cut();
        let exhausted = !stale && matches!(a.projection.older(), OlderEdge::Exhausted);
        let blocked_too_large = matches!(a.projection.older(), OlderEdge::BlockedTooLarge { .. });
        let rows = match self.goal {
            PageGoal::Before { before, .. } if !stale => {
                a.rows(|_, message| message.position < before)
            }
            PageGoal::Newest => a.rows(|_, _| true),
            PageGoal::MissedMessages | PageGoal::Before { .. } => Vec::new(),
        };
        let satisfied = match self.goal {
            PageGoal::Newest => true,
            PageGoal::MissedMessages => !stale,
            PageGoal::Before { .. } => !rows.is_empty(),
        };
        if self.paging == Paging::Idle && satisfied {
            return Ok(self.ready(a, rows));
        }
        let event = if self.paging == Paging::Idle {
            Event::RequestOlder {
                needs_fresh_cut: a.projection.older_needs_fresh_cut(),
                exhausted,
                blocked_too_large,
            }
        } else {
            Event::PagePublished {
                satisfied,
                exhausted,
                blocked_too_large,
            }
        };
        self.perform(a, event, rows)
    }

    fn perform(
        &mut self,
        a: &mut Attachment,
        event: Event,
        rows: Vec<Value>,
    ) -> Result<PageStep, Response> {
        let request = match self.paging.advance(event) {
            Some(Effect::SendNewest) => a.projection.refresh_newest(),
            Some(Effect::SendReplacementNewest) => {
                a.cursors.clear();
                a.forget_first_page();
                a.projection.refresh_newest()
            }
            Some(Effect::RespondReplacement) => {
                a.replace_history = true;
                if matches!(event, Event::StartAgain(_)) {
                    // A second restart spent this job's one fresh read.
                    a.cursors.clear();
                    a.forget_first_page();
                }
                return Ok(PageStep::Ready(match self.goal {
                    PageGoal::Newest => a.page_response(rows, None),
                    PageGoal::Before { .. } | PageGoal::MissedMessages => a.live_tail_page(),
                }));
            }
            Some(Effect::SendOlder) => {
                let Some(request) = a.projection.request_older() else {
                    return Err(self.failed(if a.projection.in_flight().is_some() {
                        Event::Superseded
                    } else {
                        Event::InvalidPage
                    }));
                };
                request
            }
            Some(Effect::RespondReady | Effect::RespondEmptyExhausted) => {
                return Ok(self.ready(a, rows));
            }
            Some(Effect::RespondFailure(PagingFailure::MessageTooLarge))
                if matches!(self.goal, PageGoal::Newest) =>
            {
                return Ok(PageStep::Ready(a.unavailable_page(words::NEWEST_TOO_LARGE)));
            }
            Some(Effect::RespondFailure(reason)) => return Err(page_failure(reason)),
            None => return Err(page_failure(PagingFailure::InvalidPage)),
        };
        Ok(PageStep::Read(
            a.send_page(request, PagePurpose::Transcript),
        ))
    }

    fn ready(&self, a: &mut Attachment, rows: Vec<Value>) -> PageStep {
        PageStep::Ready(match &self.goal {
            PageGoal::Newest => a.page_response(rows, None),
            PageGoal::MissedMessages => a.live_tail_page(),
            PageGoal::Before { token, .. } => {
                // A tail refresh can overlap the prefix still on screen. Keep the
                // longer prefix so that live edits continue to reach those rows.
                let extends_prefix = a.first_window.as_ref().is_none_or(|window| {
                    let current = a.projection.messages().first();
                    let held = window.messages.messages();
                    !current
                        .is_some_and(|row| held.iter().skip(1).any(|m| m.identity == row.identity))
                });
                if extends_prefix {
                    a.remember_displayed_page();
                }
                a.page_response(rows, Some(token))
            }
        })
    }
}

pub(crate) enum PageStep {
    Read(PageRequest),
    Ready(Response),
}

impl Attachment {
    pub(crate) fn record_older_edge(&mut self, ticket: &PageTicket) {
        self.cursors.set_next(match self.projection.older() {
            OlderEdge::PinnedMore { before, .. } => Some((
                format!("{}-{}-{}", ticket.open_id, ticket.epoch, ticket.sequence),
                *before,
            )),
            _ => None,
        });
    }

    fn page_response(&mut self, mut rows: Vec<Value>, cursor: Option<&str>) -> Response {
        if (cursor.is_none() || !rows.is_empty())
            && matches!(self.projection.older(), OlderEdge::Exhausted)
            && let Some(origin) = &self.fork_row
        {
            rows.push(origin.clone());
        }
        let previous = match cursor {
            Some(value) => Some(
                self.cursors
                    .issue(format!("latest-{value}"), PageEdge::LiveTail),
            ),
            // Publishing a search cut clears the attachment's cursor table.
            None if self.projection.newer_trimmed() => Some(
                self.cursors
                    .issue("latest-trimmed".into(), PageEdge::LiveTail),
            ),
            None => None,
        };
        let next = self.cursors.issue_next();
        json_response(
            200,
            json!({
                "data":rows, "cursor":{"next":next,"previous":previous},
                "newerTrimmed":self.projection.newer_trimmed()
            }),
        )
    }

    /// A page that lists oldest first: `limit` rows or more from message `start` on, or
    /// every row that is left. OpenCode takes a shorter page for the end of the session.
    pub(crate) fn ascending_page(&mut self, start: usize, limit: usize) -> Response {
        let window = self
            .first_window
            .as_ref()
            .map_or(&self.projection, |first| &first.messages);
        let rows_of = |range: std::ops::Range<usize>| {
            window_rows(window, &self.labels, self.opened_at_ms, |index, _| {
                range.contains(&index)
            })
        };
        let messages = window.messages();
        let count = messages.len();
        let mut end = count.min(start.saturating_add(limit));
        let mut rows = rows_of(start..end);
        while rows.len() < limit && end < count {
            end = count.min(end + limit - rows.len());
            rows = rows_of(start..end);
        }
        if start == 0
            && matches!(window.older(), OlderEdge::Exhausted)
            && let Some(origin) = &self.fork_row
        {
            rows.push(origin.clone());
        }
        rows.reverse();
        let place = |index: usize| messages.get(index).map(|message| message.position);
        let older = place(start).filter(|_| start > 0);
        let newer = end.checked_sub(1).and_then(place).filter(|_| end < count);
        let newer_trimmed = window.newer_trimmed();
        let previous = older.map(|before| {
            self.cursors.issue(
                format!("before-{}", before.0),
                PageEdge::OlderThanAscending(before),
            )
        });
        let next = newer.map(|after| {
            self.cursors.issue(
                format!("after-{}", after.0),
                PageEdge::NewerThanAscending(after),
            )
        });
        json_response(
            200,
            json!({
                "data":rows, "cursor":{"next":next,"previous":previous},
                "newerTrimmed":newer_trimmed
            }),
        )
    }

    pub(crate) fn live_tail_page(&self) -> Response {
        // A short newer page makes OpenCode request a fresh head.
        json_response(
            200,
            json!({
                "data": [], "cursor": {"next": null, "previous": null},
                "newerTrimmed": self.projection.newer_trimmed()
            }),
        )
    }

    /// Takes a page the gateway answered into the window, or says why there is none.
    pub(crate) fn publish_page(
        &mut self,
        ticket: &PageTicket,
        reply: ReadPageReply,
    ) -> Result<(), PageRefusal> {
        let fenced = self.projection.approvals_fenced();
        let delta = self
            .projection
            .publish(ticket.clone(), reply)
            .map_err(|_| PageRefusal::Invalid)?;
        match delta {
            WindowDelta::Replaced { .. } | WindowDelta::PrependedOlder { .. } => {
                if fenced && !self.projection.approvals_fenced() {
                    self.queue_approval_refresh();
                }
                self.record_older_edge(ticket);
                Ok(())
            }
            WindowDelta::IgnoredStale => Err(PageRefusal::Superseded),
            WindowDelta::Notice(ProjectionNotice::MessageTooLarge { .. })
                if ticket.selector_kind == PageSelectorKind::Newest =>
            {
                self.cursors.clear();
                self.forget_first_page();
                self.replace_history = self.live_during_page;
                if fenced && !self.projection.approvals_fenced() {
                    self.queue_approval_refresh();
                }
                Ok(())
            }
            WindowDelta::Notice(notice) => {
                if matches!(notice, ProjectionNotice::StartAgain { .. }) {
                    // Keep issued boundaries for queued readers and for retry after the cap.
                    self.cursors.set_next(None);
                    self.forget_first_page();
                }
                Err(PageRefusal::Notice(notice))
            }
        }
    }
}

/// Why a page the gateway answered did not reach the window.
pub(crate) enum PageRefusal {
    Invalid,
    Superseded,
    Notice(ProjectionNotice),
}

/// OpenCode drops the bodies of undeclared statuses on message.list.
pub(crate) fn page_failure(reason: PagingFailure) -> Response {
    let (status, message) = match reason {
        PagingFailure::SessionChanged => (400, words::PAGE_SESSION_CHANGED),
        PagingFailure::AttachmentRevoked => (404, words::PAGE_REVOKED),
        PagingFailure::MessageTooLarge => (400, words::MESSAGE_TOO_LARGE),
        PagingFailure::PageUnavailable => (500, words::PAGE_UNAVAILABLE),
        PagingFailure::ResyncExhausted => (400, words::PAGE_RESYNC_EXHAUSTED),
        PagingFailure::InvalidPage => (500, words::PAGE_INVALID),
    };
    json_response(status, json!({"message":message,"error":message}))
}
