//! What a page request works toward, and the next step that brings it there: an answer
//! from the messages loaded, or one more read.
use crate::{
    JumpRefusal,
    opencode_route_table::{json_response, refusal},
    opencode_transport::Attachment,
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
    /// The first page of the session, oldest first.
    Oldest { limit: usize },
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
    fn purpose(&self) -> PagePurpose {
        match self.goal {
            PageGoal::Oldest { .. } => PagePurpose::Jump,
            PageGoal::Newest | PageGoal::Before { .. } | PageGoal::MissedMessages => {
                PagePurpose::Transcript
            }
        }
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

    fn page_response(&mut self, rows: Vec<Value>, cursor: Option<&str>) -> Response {
        let previous = cursor.map(|value| {
            self.cursors
                .issue(format!("latest-{value}"), PageEdge::LiveTail)
        });
        json_response(
            200,
            json!({
                "data":rows, "cursor":{"next":self.cursors.next(),"previous":previous},
                "newerTrimmed":self.projection.newer_trimmed()
            }),
        )
    }

    /// A page that lists oldest first: `limit` rows or more from message `start` on, or
    /// every row that is left. OpenCode takes a shorter page for the end of the session.
    fn ascending_page(&mut self, start: usize, limit: usize) -> Response {
        let messages = self.projection.messages();
        let count = messages.len();
        let mut end = count.min(start.saturating_add(limit));
        let mut rows = self.rows(|index, _| (start..end).contains(&index));
        while rows.len() < limit && end < count {
            end = count.min(end + limit - rows.len());
            rows = self.rows(|index, _| (start..end).contains(&index));
        }
        rows.reverse();
        let place = |index: usize| messages.get(index).map(|message| message.position);
        let older = place(start).filter(|_| start > 0);
        let newer = end.checked_sub(1).and_then(place).filter(|_| end < count);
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
                "newerTrimmed":self.projection.newer_trimmed()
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

    pub(crate) fn page_from_edge(
        &mut self,
        token: &str,
        limit: usize,
        job: &mut PageJob,
    ) -> Result<PageStep, Response> {
        let stale = || refusal(409, "stale cursor");
        let edge = self.cursors.edge(token).ok_or_else(stale)?;
        let messages = self.projection.messages();
        Ok(PageStep::Ready(match edge {
            PageEdge::LiveTail => self.live_tail_page(),
            // OpenCode can keep a prefix across a head refresh. Only the
            // boundary survives. Every read must use the gateway's current pin.
            PageEdge::OlderThan(before) => {
                self.abandon_jump();
                job.goal = PageGoal::Before {
                    token: token.to_owned(),
                    before,
                };
                return self.next_step(job);
            }
            PageEdge::OlderThanAscending(before) => {
                let end = messages.partition_point(|message| message.position < before);
                if end == 0 {
                    return Err(stale());
                }
                self.ascending_page(end.saturating_sub(limit), limit.min(end))
            }
            PageEdge::NewerThanAscending(after) => {
                let start = messages.partition_point(|message| message.position <= after);
                // The window moved past this edge, so what follows it is not known here.
                if start == 0 {
                    self.live_tail_page()
                } else {
                    self.ascending_page(start, limit)
                }
            }
        }))
    }

    /// Takes the page of a search hit, for the store's next request to carry.
    pub(crate) fn publish_jump(
        &mut self,
        ticket: &PageTicket,
        reply: ReadPageReply,
    ) -> Result<(), JumpRefusal> {
        self.publish_page(ticket, reply)?;
        // Edges of the replaced window lead nowhere in this one.
        self.cursors.clear();
        self.record_older_edge(ticket);
        self.started_live_messages.clear();
        self.jump_published = true;
        Ok(())
    }

    pub(crate) fn fresh_cut(
        &mut self,
        job: &mut PageJob,
        reason: &str,
    ) -> Result<PageStep, Response> {
        if std::mem::replace(&mut job.fresh_cut_taken, true) {
            return Err(refusal(409, reason));
        }
        let request = self.projection.refresh_newest();
        Ok(PageStep::Read(self.send_page(request, job.purpose())))
    }

    /// Answers `job` from the messages loaded, or names the read that brings it closer.
    pub(crate) fn next_step(&mut self, job: &mut PageJob) -> Result<PageStep, Response> {
        let unpinned = "no older pin";
        if self.projection.needs_fresh_cut() && !matches!(job.goal, PageGoal::Newest) {
            return self.fresh_cut(job, unpinned);
        }
        let whole = matches!(self.projection.older(), OlderEdge::Exhausted);
        match &job.goal {
            PageGoal::Newest => {
                let rows = self.rows(|_, _| true);
                return Ok(PageStep::Ready(self.page_response(rows, None)));
            }
            PageGoal::MissedMessages => return Ok(PageStep::Ready(self.live_tail_page())),
            PageGoal::Before { token, before } => {
                let rows = self.rows(|_, message| message.position < *before);
                if !rows.is_empty() || whole {
                    let token = token.clone();
                    return Ok(PageStep::Ready(self.page_response(rows, Some(&token))));
                }
                if job.older_reads == MAX_RESYNC_STEPS {
                    return Err(refusal(409, "stale cursor"));
                }
            }
            PageGoal::Oldest { limit } if whole => {
                // A page short of the limit reads as the whole session. Never pass a window
                // cut for its size off as one.
                if self.projection.newer_trimmed() && self.rows(|_, _| true).len() < *limit {
                    return Err(refusal(409, "the first page does not fit"));
                }
                return Ok(PageStep::Ready(self.ascending_page(0, *limit)));
            }
            PageGoal::Oldest { .. } => {}
        }
        job.older_reads += 1;
        if let Some(request) = self.projection.request_older() {
            return Ok(PageStep::Read(self.send_page(request, job.purpose())));
        }
        if self.projection.in_flight().is_some()
            || matches!(self.projection.older(), OlderEdge::BlockedTooLarge { .. })
        {
            return Err(refusal(409, unpinned));
        }
        self.fresh_cut(job, unpinned)
    }

    /// Takes a page the gateway answered into the window, or says why there is none.
    pub(crate) fn publish_page(
        &mut self,
        ticket: &PageTicket,
        reply: ReadPageReply,
    ) -> Result<(), PageRefusal> {
        let delta = self
            .projection
            .publish(ticket.clone(), reply)
            .map_err(|_| PageRefusal::Invalid)?;
        match delta {
            WindowDelta::Replaced { .. } | WindowDelta::PrependedOlder { .. } => {
                self.record_older_edge(ticket);
                Ok(())
            }
            WindowDelta::IgnoredStale => Err(PageRefusal::Superseded),
            WindowDelta::Notice(notice) => {
                if matches!(notice, ProjectionNotice::StartAgain { .. }) {
                    self.cursors.clear();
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
