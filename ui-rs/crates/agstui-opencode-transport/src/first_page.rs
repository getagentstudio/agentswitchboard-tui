//! `Home`: the first page of a session, reached by paging older from a fresh cut.
//!
//! The walk fills a window of its own. OpenCode can stop waiting for the page without a
//! word (`End`, a scroll), so the window that follows the live tail never depends on it.
use crate::{
    SwitchboardTransport,
    attached_session::Attachment,
    first_window::{FirstPageWalk, FirstWindow},
    opencode_route_table::refusal,
    opencode_transport::{Reply, Screen},
    page_in_flight::{PagePurpose, PageRequest},
    page_steps::{PageRefusal, retired_pin},
    session_events::prior_message_row,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::{
    observation_records::{SessionObservation, TranscriptEvent},
    session_contract::SessionRef,
    session_read_wire::ReadPageReply,
};
use agstui_projection::{
    ObservationDelta, OlderEdge, PageTicket, ProjectedMessage, ProjectionLimits, SessionProjection,
    WindowDelta,
};
use serde_json::Value;

/// A message of the first page that a live event changed, and its row before that.
pub(crate) struct FirstPageChange {
    pub message: ProjectedMessage,
    pub previous: Value,
}

enum WalkStep {
    Read(PageRequest),
    Ready(Response),
}

/// The window's oldest messages reach the first one, and nothing newer is missing.
fn holds_whole_session(window: &SessionProjection) -> bool {
    window.as_of().is_some()
        && matches!(window.older(), OlderEdge::Exhausted)
        && !window.newer_trimmed()
        && !window.needs_fresh_cut()
}

impl Attachment {
    fn begin_first_page(
        &mut self,
        limit: usize,
        limits: ProjectionLimits,
    ) -> Result<WalkStep, Response> {
        if holds_whole_session(&self.projection) {
            self.remember_displayed_page();
            self.abandon_page();
            return Ok(WalkStep::Ready(self.ascending_page(0, limit)));
        }
        self.walks += 1;
        // Counted down, so no ticket of a walk is one of the live window's.
        let open_id = u64::MAX - self.walks;
        let (messages, ticket, args) =
            SessionProjection::open(self.target.clone(), open_id, limits)
                .map_err(|_| refusal(409, "invalid attachment"))?;
        self.abandon_page();
        let walk = FirstPageWalk {
            window: FirstWindow { open_id, messages },
            limit,
            fresh_cut_taken: false,
        };
        Ok(WalkStep::Read(self.send_page(
            (ticket, args),
            PagePurpose::FirstPage(Box::new(walk)),
        )))
    }

    /// Takes one page into the walk, then reads on or answers with the first page.
    fn continue_walk(
        &mut self,
        ticket: &PageTicket,
        reply: ReadPageReply,
    ) -> Result<WalkStep, Response> {
        let superseded = || refusal(409, "superseded page");
        // Out of the slot until the next read puts it back, so a failed walk is gone.
        let mut walk = self.take_walk(ticket).ok_or_else(superseded)?;
        if let Some(reason) = retired_pin(ticket, &reply) {
            if std::mem::replace(&mut walk.fresh_cut_taken, true) {
                return Err(refusal(
                    409,
                    &format!("StartAgain {{ reason: {reason:?} }}"),
                ));
            }
            let request = walk.window.messages.refresh_newest();
            return Ok(WalkStep::Read(
                self.send_page(request, PagePurpose::FirstPage(walk)),
            ));
        }
        let delta = walk
            .window
            .messages
            .publish(ticket.clone(), reply)
            .map_err(|_| PageRefusal::Invalid.response())?;
        match delta {
            WindowDelta::Replaced { .. } | WindowDelta::PrependedOlder { .. } => {}
            WindowDelta::IgnoredStale => return Err(superseded()),
            WindowDelta::Notice(notice) => return Err(PageRefusal::Notice(notice).response()),
        }
        if let Some(request) = walk.window.messages.request_older() {
            return Ok(WalkStep::Read(
                self.send_page(request, PagePurpose::FirstPage(walk)),
            ));
        }
        if walk.window.messages.needs_fresh_cut()
            || !matches!(walk.window.messages.older(), OlderEdge::Exhausted)
        {
            return Err(refusal(409, "no older pin"));
        }
        // A page short of the limit reads as the whole session. Never pass a window cut for
        // its size off as one.
        if walk.window.messages.newer_trimmed()
            && walk.window.messages.messages().len() < walk.limit
        {
            return Err(refusal(409, "the first page does not fit"));
        }
        let limit = walk.limit;
        self.first_window = Some(walk.window);
        Ok(WalkStep::Ready(self.ascending_page(0, limit)))
    }

    /// Feeds a live message to the first page too. Only a change to a message it holds is
    /// returned: OpenCode adds new messages at the tail alone.
    pub(crate) fn change_first_page(
        &mut self,
        observation: &SessionObservation,
    ) -> Option<FirstPageChange> {
        let (SessionObservation::Live { cursor, record }
        | SessionObservation::History { cursor, record }) = observation
        else {
            return None;
        };
        if !matches!(record.event, TranscriptEvent::SessionItem { .. }) {
            return None;
        }
        let copy = || SessionObservation::Live {
            cursor: *cursor,
            record: record.clone(),
        };
        if let Some(window) = self.walk_window_mut() {
            // The walk answers with its messages later, this change among them.
            window.apply(copy());
        }
        let opened_at_ms = self.opened_at_ms;
        let window = self.first_window.as_mut()?;
        let (stable_id, previous) = prior_message_row(
            &self.labels,
            window.messages.messages(),
            observation,
            opened_at_ms,
        )?;
        let Some(ObservationDelta::ItemApplied {
            usage_only: false,
            message_stable_id,
            ..
        }) = window.apply(copy())
        else {
            return None;
        };
        let message = window.messages.messages().iter().find(|message| {
            message.stable_id == message_stable_id && message.stable_id == stable_id
        })?;
        Some(FirstPageChange {
            message: message.clone(),
            previous,
        })
    }

    /// Lets the first page go once live messages can have been missed.
    pub(crate) fn forget_first_page(&mut self) {
        self.first_window = None;
        if self.walk_window_mut().is_some() {
            self.abandon_page();
        }
    }
}

impl SwitchboardTransport {
    /// Answers with the first page, oldest first. `None` while the session shows nothing yet.
    pub(crate) async fn first_page(&self, id: &str, limit: usize) -> Option<Reply> {
        let (target, generation, mut step) = {
            let mut state = self.lock();
            let generation = state.generation;
            let target = state.focused.clone().filter(|t| t.session_id == id)?;
            let a = shown_attachment(&mut state, &target, generation)?;
            if a.unavailable_reason.is_some() || a.projection.as_of().is_none() {
                return None;
            }
            (target, generation, a.begin_first_page(limit, self.limits))
        };
        Some(loop {
            let request = match step {
                Ok(WalkStep::Read(request)) => request,
                Ok(WalkStep::Ready(response)) => break Ok(response),
                Err(refused) => break Err(refused),
            };
            let exchanged = self.exchange_page(request).await;
            let shown = shown_attachment(&mut self.lock(), &target, generation).is_some();
            let Some((pending, answer)) = exchanged else {
                break Err(refusal(
                    409,
                    if shown {
                        "superseded page"
                    } else {
                        "session changed"
                    },
                ));
            };
            let Ok(reply) = answer else {
                break Err(refusal(502, "page unavailable"));
            };
            let mut state = self.lock();
            step = shown_attachment(&mut state, &target, generation)
                .ok_or_else(|| refusal(409, "session changed"))
                .and_then(|a| a.continue_walk(&pending.ticket, reply));
            if matches!(step, Ok(WalkStep::Ready(_))) && self.name_from_history(&mut state) {
                drop(state);
                self.notify_change();
            }
        })
    }
}

fn shown_attachment<'a>(
    state: &'a mut Screen,
    target: &SessionRef,
    generation: u64,
) -> Option<&'a mut Attachment> {
    if state.focused.as_ref() != Some(target) || state.generation != generation {
        return None;
    }
    state
        .attachment
        .as_mut()
        .filter(|a| &a.target == target && !a.projection.revoked())
}
