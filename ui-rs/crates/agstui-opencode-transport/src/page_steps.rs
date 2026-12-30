//! What a page request works toward, and the next step that brings it there: an answer
//! from the messages loaded, or one more read.
use crate::{
    attached_session::{Attachment, window_rows},
    opencode_route_table::{json_response, refusal},
    page_cursors::PageEdge,
    page_in_flight::{PagePurpose, PageRequest},
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, ReadPageReply, StartAgainReason,
};
use agstui_projection::{OlderEdge, PageSelectorKind, PageTicket, ProjectionNotice, WindowDelta};
use serde_json::{Value, json};

// The most older pages one request reads to get back to its boundary.
const MAX_RESYNC_STEPS: usize = 8;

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
    older_reads: usize,
    fresh_cut_taken: bool,
}

impl PageJob {
    pub(crate) fn new(goal: PageGoal) -> Self {
        Self {
            goal,
            older_reads: 0,
            fresh_cut_taken: false,
        }
    }
    pub(crate) fn missed_messages() -> Self {
        Self::new(PageGoal::MissedMessages)
    }

    pub(crate) fn answer_edge(
        &mut self,
        a: &mut Attachment,
        token: &str,
        limit: usize,
    ) -> Result<PageStep, Response> {
        let stale = || refusal(409, "stale cursor");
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

    pub(crate) fn fresh_cut(
        &mut self,
        a: &mut Attachment,
        reason: &str,
    ) -> Result<PageStep, Response> {
        if std::mem::replace(&mut self.fresh_cut_taken, true) {
            return Err(refusal(409, reason));
        }
        let request = a.projection.refresh_newest();
        Ok(PageStep::Read(
            a.send_page(request, PagePurpose::Transcript),
        ))
    }

    /// Answers from the messages loaded, or names the read that brings it closer.
    pub(crate) fn next_step(&mut self, a: &mut Attachment) -> Result<PageStep, Response> {
        let unpinned = "no older pin";
        if a.projection.needs_fresh_cut() && !matches!(self.goal, PageGoal::Newest) {
            return self.fresh_cut(a, unpinned);
        }
        let whole = matches!(a.projection.older(), OlderEdge::Exhausted);
        match &self.goal {
            PageGoal::Newest if a.projection.newest_too_large() => {
                return Ok(PageStep::Ready(a.unavailable_page(
                    "The newest message is too large to show here.",
                )));
            }
            PageGoal::Newest => {
                let rows = a.rows(|_, _| true);
                return Ok(PageStep::Ready(a.page_response(rows, None)));
            }
            PageGoal::MissedMessages => return Ok(PageStep::Ready(a.live_tail_page())),
            PageGoal::Before { token, before } => {
                let rows = a.rows(|_, message| message.position < *before);
                if !rows.is_empty() || whole {
                    // A tail refresh can walk back into a page the store
                    // still shows. Keep the longer prefix for live edits.
                    let extends_prefix = a.first_window.as_ref().is_none_or(|window| {
                        let current = a.projection.messages().first();
                        let held = window.messages.messages();
                        !current.is_some_and(|row| {
                            held.iter().skip(1).any(|m| m.identity == row.identity)
                        })
                    });
                    if extends_prefix {
                        a.remember_displayed_page();
                    }
                    let token = token.clone();
                    return Ok(PageStep::Ready(a.page_response(rows, Some(&token))));
                }
                if self.older_reads == MAX_RESYNC_STEPS {
                    return Err(refusal(409, "stale cursor"));
                }
            }
        }
        self.older_reads += 1;
        if let Some(request) = a.projection.request_older() {
            return Ok(PageStep::Read(
                a.send_page(request, PagePurpose::Transcript),
            ));
        }
        if a.projection.in_flight().is_some()
            || matches!(a.projection.older(), OlderEdge::BlockedTooLarge { .. })
        {
            return Err(refusal(409, unpinned));
        }
        self.fresh_cut(a, unpinned)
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
        if matches!(self.projection.older(), OlderEdge::Exhausted)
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

    fn live_tail_page(&self) -> Response {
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
                    self.cursors.clear();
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

impl PageRefusal {
    pub(crate) fn response(&self) -> Response {
        match self {
            Self::Invalid => refusal(502, "invalid page"),
            Self::Superseded => refusal(409, "superseded page"),
            Self::Notice(ProjectionNotice::MessageTooLarge { .. }) => {
                let message = agstui_projection::router_reason_words::MESSAGE_TOO_LARGE;
                crate::opencode_route_table::json_response(
                    400,
                    serde_json::json!({"message":message,"error":message}),
                )
            }
            Self::Notice(notice) => refusal(409, &format!("{notice:?}")),
        }
    }
}

/// The gateway let go of the pin an older page continues. The history itself is unchanged.
pub(crate) fn retired_pin(ticket: &PageTicket, reply: &ReadPageReply) -> Option<StartAgainReason> {
    match reply {
        ReadPageReply::StartAgain {
            reason: reason @ (StartAgainReason::PinExpired | StartAgainReason::RangeDirty),
            ..
        } if ticket.selector_kind == PageSelectorKind::OlderThan => Some(*reason),
        _ => None,
    }
}
