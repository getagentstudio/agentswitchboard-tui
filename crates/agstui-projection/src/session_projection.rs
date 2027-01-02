use crate::{
    EphemeralLivePart, ObservationDelta, OlderEdge, PageSelectorKind, PageTicket, ProjectedMessage,
    ProjectionLimits, ProjectionNotice, PublishError, RetainedWindowSummary, StreamEndAction,
    WindowDelta,
    item_decoder::DecodedItem,
    live_parts::LiveParts,
    pending_page::{PendingLive, PendingPage, PendingRead},
    retained_window::{LiveChange, RetainedWindow},
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    SessionAccountSwitchOutcome, SessionAccountSwitchState,
};
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, EndReason, QueuePauseReason, SessionObservation, TranscriptEvent, TurnActivity,
        WaitingPromptSummary,
    },
    session_contract::SessionRef,
    session_read_wire::{
        AssembledPage, PageEdge, PageSelector, ReadPageArguments, ReadPageReply, SearchHitRef,
        SessionPosition,
    },
};

/// Owns the transcript for one open attachment. Callers assign a distinct nonzero
/// open ID on each attachment, even when reopening the same session.
#[derive(Debug, Eq, PartialEq)]
pub struct SessionProjection {
    target: SessionRef,
    open_id: u64,
    limits: ProjectionLimits,
    epoch: u64,
    sequence: u64,
    pending: Option<PendingPage>,
    pin_epoch: u64,
    older: OlderEdge,
    as_of: Option<SessionPosition>,
    window: RetainedWindow,
    parts: LiveParts,
    cursor: Option<Cursor>,
    title: Option<String>,
    account_event_revision: u64,
    pub current_account_profile_id: Option<String>,
    pub current_account_label: Option<String>,
    pub account_switch_state: SessionAccountSwitchState,
    pub last_account_switch_outcome: Option<SessionAccountSwitchOutcome>,
    pub unreadable_waiting: Option<std::num::NonZeroU32>,
    waiting_prompts: Vec<WaitingPromptSummary>,
    queue_paused: Option<QueuePauseReason>,
    running_turn_id: Option<String>,
    unobserved_turn: Option<String>,
    needs_fresh_cut: bool,
    observation_lost: bool,
    newest_too_large: bool,
    snapshot_received: bool,
    revoked: bool,
}

impl SessionProjection {
    pub fn open(
        target: SessionRef,
        open_id: u64,
        limits: ProjectionLimits,
    ) -> Result<(Self, PageTicket, ReadPageArguments), PublishError> {
        if open_id == 0 {
            return Err(PublishError::InvalidPage("zero open id"));
        }
        let mut projection = Self {
            target,
            open_id,
            limits,
            epoch: 0,
            sequence: 0,
            pending: None,
            pin_epoch: 0,
            older: OlderEdge::Exhausted,
            as_of: None,
            window: RetainedWindow::default(),
            parts: LiveParts::default(),
            cursor: None,
            title: None,
            account_event_revision: 0,
            current_account_profile_id: None,
            current_account_label: None,
            account_switch_state: SessionAccountSwitchState::Idle,
            last_account_switch_outcome: None,
            unreadable_waiting: None,
            waiting_prompts: Vec::new(),
            queue_paused: None,
            running_turn_id: None,
            unobserved_turn: None,
            needs_fresh_cut: false,
            observation_lost: false,
            newest_too_large: false,
            snapshot_received: false,
            revoked: false,
        };
        let (ticket, args) = projection.refresh_newest();
        Ok((projection, ticket, args))
    }
    pub fn detach(self) -> SessionRef {
        self.target
    }
    pub fn messages(&self) -> &[ProjectedMessage] {
        &self.window.messages
    }
    /// Last readable context snapshot in this turn, including only its own cost.
    /// Earlier records stay indexed for paging and replacement by item ID.
    pub fn context_usage(
        &self,
        turn: &str,
    ) -> Option<&[switchboard_session_payloads::UsageReading]> {
        use switchboard_session_payloads::UsageMetric;
        self.messages()
            .iter()
            .rev()
            .flat_map(|message| message.items.iter().rev())
            .find_map(|item| {
                let crate::ProjectedItem::Usage {
                    turn_id: Some(id),
                    readings,
                    ..
                } = item
                else {
                    return None;
                };
                (id == turn
                    && readings
                        .iter()
                        .any(|reading| reading.metric == UsageMetric::ContextUsed))
                .then_some(readings.as_slice())
            })
    }

    pub fn retained_bytes(&self) -> usize {
        self.window.bytes
    }
    pub fn retained(&self) -> Option<RetainedWindowSummary> {
        self.window.summary()
    }
    /// Preserve a bounded page for edits while the live tail moves on. The
    /// reader owns no follow, in-flight read, or continuation of the live pin.
    pub fn reading_window(&self, open_id: u64) -> Option<Self> {
        if self.revoked || self.needs_fresh_cut || self.newest_too_large {
            return None;
        }
        let first = self.messages().first()?;
        let (mut reader, ticket, _) = Self::open(self.target.clone(), open_id, self.limits).ok()?;
        reader.cancel_in_flight(ticket);
        reader.as_of = Some(self.as_of.clone()?);
        reader.window = self.window.clone();
        if !matches!(self.older, OlderEdge::Exhausted) {
            reader.older = OlderEdge::UnpinnedAround {
                from: first.position,
            };
        }
        Some(reader)
    }
    /// A fresh observation owns turn and request state. A reader away from the
    /// tail keeps the old rows and their matching page boundary together.
    pub fn retain_reading_window(&mut self, previous: &mut Self) -> bool {
        if self.target != previous.target
            || self.open_id != previous.open_id
            || previous.revoked
            || previous.needs_fresh_cut
            || !previous.newer_trimmed()
            || !matches!((previous.as_of(),self.as_of()),
            (Some(SessionPosition::SavedHistory{history_id:a,..}),Some(SessionPosition::SavedHistory{history_id:b,..})) if a==b)
                && !matches!((previous.as_of(),self.as_of()),
            (Some(SessionPosition::InMemoryRun{router_run_id:a,..}),Some(SessionPosition::InMemoryRun{router_run_id:b,..})) if a==b)
        {
            return false;
        }
        std::mem::swap(&mut self.window, &mut previous.window);
        std::mem::swap(&mut self.older, &mut previous.older);
        self.as_of = previous.as_of.take();
        self.pin_epoch = previous.pin_epoch;
        self.epoch = self.epoch.max(previous.epoch);
        self.sequence = self.sequence.max(previous.sequence);
        true
    }
    pub fn newer_trimmed(&self) -> bool {
        self.window.newer_trimmed
    }
    pub fn older(&self) -> &OlderEdge {
        &self.older
    }
    pub fn as_of(&self) -> Option<&SessionPosition> {
        self.as_of.as_ref()
    }
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }
    pub fn waiting_prompts(&self) -> &[WaitingPromptSummary] {
        &self.waiting_prompts
    }
    pub fn queue_paused(&self) -> Option<QueuePauseReason> {
        self.queue_paused
    }
    pub fn running_turn_id(&self) -> Option<&str> {
        self.running_turn_id.as_deref()
    }
    pub fn turn_unresolved(&self) -> bool {
        self.unobserved_turn.is_some()
    }
    pub fn cursor(&self) -> Option<Cursor> {
        self.cursor
    }
    pub fn live_parts(&self) -> impl ExactSizeIterator<Item = &EphemeralLivePart> {
        self.parts.iter()
    }
    pub fn needs_fresh_cut(&self) -> bool {
        self.needs_fresh_cut
    }
    pub fn observation_lost(&self) -> bool {
        self.observation_lost
    }
    pub fn snapshot_received(&self) -> bool {
        self.snapshot_received
    }
    pub fn newest_too_large(&self) -> bool {
        self.newest_too_large
    }
    pub fn approvals_fenced(&self) -> bool {
        let context = if self.newest_too_large {
            self.snapshot_received
        } else {
            self.as_of.is_some()
        };
        self.revoked || self.needs_fresh_cut || !context || self.observation_lost
    }
    pub fn revoked(&self) -> bool {
        self.revoked
    }
    pub fn in_flight(&self) -> Option<&PageTicket> {
        self.pending.as_ref().map(|p| &p.ticket)
    }

    // Only a continuable edge owns a pin. Losing the edge drops the pin with it.
    pub fn pin_id(&self) -> Option<&str> {
        match &self.older {
            OlderEdge::PinnedMore { pin_id, .. } => Some(pin_id),
            _ => None,
        }
    }

    /// A cancelled head read can leave a visible boundary from a previous epoch.
    pub fn older_needs_fresh_cut(&self) -> bool {
        self.needs_fresh_cut
            || match self.older {
                OlderEdge::PinnedMore { .. } => self.pin_epoch != self.epoch,
                OlderEdge::UnpinnedAround { .. } | OlderEdge::LiveEvicted { .. } => true,
                OlderEdge::Exhausted | OlderEdge::BlockedTooLarge { .. } => false,
            }
    }

    pub fn request_older(&mut self) -> Option<(PageTicket, ReadPageArguments)> {
        if self.pending.is_some() || self.revoked || self.older_needs_fresh_cut() {
            return None;
        }
        let OlderEdge::PinnedMore { pin_id, before } = &self.older else {
            return None;
        };
        Some(self.request(PageSelector::OlderThan {
            pin_id: pin_id.clone(),
            before: *before,
        }))
    }
    pub fn refresh_newest(&mut self) -> (PageTicket, ReadPageArguments) {
        self.request(PageSelector::Newest)
    }
    pub fn request_around(&mut self, hit: SearchHitRef) -> (PageTicket, ReadPageArguments) {
        self.request(PageSelector::Around { hit })
    }
    pub fn request_newest_through_hit(
        &mut self,
        hit: SearchHitRef,
    ) -> (PageTicket, ReadPageArguments) {
        self.request(PageSelector::NewestThroughHit { hit })
    }

    fn request(&mut self, selector: PageSelector) -> (PageTicket, ReadPageArguments) {
        let (selector_kind, requested_pin) = match &selector {
            PageSelector::Newest => (PageSelectorKind::Newest, None),
            PageSelector::Around { .. } => (PageSelectorKind::Around, None),
            PageSelector::NewestThroughHit { .. } => (PageSelectorKind::NewestThroughHit, None),
            PageSelector::OlderThan { pin_id, .. } => {
                (PageSelectorKind::OlderThan, Some(pin_id.clone()))
            }
        };
        if selector_kind != PageSelectorKind::OlderThan {
            self.epoch += 1;
            self.parts = LiveParts::default();
            if let Some(previous) = self.pending.take() {
                self.needs_fresh_cut |= previous.has_unpublished_events();
            }
        }
        self.sequence += 1;
        let ticket = PageTicket {
            open_id: self.open_id,
            epoch: self.epoch,
            sequence: self.sequence,
            selector_kind,
            requested_pin,
        };
        if !self.revoked {
            self.pending = Some(PendingPage::new(ticket.clone(), &selector));
        }
        let message_limit = if selector_kind == PageSelectorKind::NewestThroughHit {
            self.limits.search_open_message_limit()
        } else {
            self.limits.page_message_limit()
        };
        (
            ticket,
            ReadPageArguments {
                target: self.target.clone(),
                selector,
                message_limit,
                max_bytes: self.limits.page_max_bytes(),
            },
        )
    }
    pub fn cancel_in_flight(&mut self, ticket: PageTicket) -> bool {
        let Some(pending) = self.pending.take_if(|p| p.ticket == ticket) else {
            return false;
        };
        self.needs_fresh_cut |= pending.has_unpublished_events();
        true
    }
    pub fn fail_in_flight(&mut self, ticket: PageTicket, cause: String) -> WindowDelta {
        if self.cancel_in_flight(ticket) {
            WindowDelta::Notice(ProjectionNotice::TransportFailed { cause })
        } else {
            WindowDelta::IgnoredStale
        }
    }

    /// Invalid pages leave the ticket available for correction or cancellation,
    /// but discard observations collected against the rejected cut.
    pub fn publish(
        &mut self,
        ticket: PageTicket,
        reply: ReadPageReply,
    ) -> Result<WindowDelta, PublishError> {
        let actual = match &reply {
            ReadPageReply::Ok { target, .. }
            | ReadPageReply::MessageTooLarge { target, .. }
            | ReadPageReply::HitTooDeep { target, .. }
            | ReadPageReply::HitExpired { target }
            | ReadPageReply::StartAgain { target, .. } => target,
        };
        if actual != &self.target {
            return Err(PublishError::TargetMismatch {
                expected: Box::new(self.target.clone()),
                actual: Box::new(actual.clone()),
            });
        }
        let Some(mut pending) = self.pending.take_if(|p| p.ticket == ticket) else {
            return Ok(WindowDelta::IgnoredStale);
        };
        let unpublished = pending.has_unpublished_events();
        let delta = match reply {
            ReadPageReply::Ok { page, .. } => {
                let result = self.publish_page(&mut pending, page);
                if result.is_err() {
                    if let Some(live) = pending.fresh_live() {
                        *live = PendingLive::default();
                    }
                    self.pending = Some(pending);
                    self.needs_fresh_cut |= unpublished;
                }
                return result;
            }
            ReadPageReply::MessageTooLarge {
                needed_bytes,
                limit_bytes,
                ..
            } => {
                if ticket.selector_kind == PageSelectorKind::Newest {
                    // Refusal never repairs a gap in an older transcript.
                    self.newest_too_large = true;
                    self.older = OlderEdge::Exhausted;
                    return Ok(WindowDelta::Notice(ProjectionNotice::MessageTooLarge {
                        needed_bytes,
                        limit_bytes,
                    }));
                }
                if matches!(pending.read, PendingRead::Older { .. }) {
                    self.older = OlderEdge::BlockedTooLarge {
                        needed_bytes,
                        limit_bytes,
                    };
                }
                WindowDelta::Notice(ProjectionNotice::MessageTooLarge {
                    needed_bytes,
                    limit_bytes,
                })
            }
            ReadPageReply::HitTooDeep { limit, .. } => {
                WindowDelta::Notice(ProjectionNotice::HitTooDeep { limit })
            }
            ReadPageReply::HitExpired { .. } => WindowDelta::Notice(ProjectionNotice::HitExpired),
            ReadPageReply::StartAgain { reason, .. } => {
                self.invalidate();
                WindowDelta::Notice(ProjectionNotice::StartAgain { reason })
            }
        };
        self.needs_fresh_cut |= unpublished;
        Ok(delta)
    }

    fn publish_page(
        &mut self,
        pending: &mut PendingPage,
        page: AssembledPage,
    ) -> Result<WindowDelta, PublishError> {
        let ticket = &pending.ticket;
        let kind = ticket.selector_kind;
        let mut incoming = RetainedWindow::decode(page.messages, &page.as_of)?;
        let count = incoming.messages.len();
        if kind == PageSelectorKind::Newest
            && (u32::try_from(count).unwrap_or(u32::MAX) > self.limits.page_message_limit()
                || incoming.bytes
                    > usize::try_from(self.limits.page_max_bytes()).unwrap_or(usize::MAX))
        {
            return Err(PublishError::InvalidPage(
                "newest page exceeded requested limits",
            ));
        }
        if incoming
            .messages
            .iter()
            .any(|m| m.estimated_bytes > self.limits.max_retained_bytes())
        {
            return Err(PublishError::InvalidPage("message exceeds retained bytes"));
        }
        let mut older = match page.older {
            PageEdge::Exhausted => OlderEdge::Exhausted,
            PageEdge::More { from } => {
                if incoming.messages.first().map(|m| m.position) != Some(from) {
                    return Err(PublishError::InvalidPage("invalid older edge"));
                }
                if kind == PageSelectorKind::Around {
                    OlderEdge::UnpinnedAround { from }
                } else {
                    OlderEdge::PinnedMore {
                        pin_id: page.pin_id.clone(),
                        before: from,
                    }
                }
            }
        };
        let (around_item, live) = match &mut pending.read {
            PendingRead::Fresh { around_item, live } => (around_item, live),
            PendingRead::Older { before } => {
                let before = *before;
                let pin = Some(page.pin_id.as_str());
                let oldest = self
                    .messages()
                    .first()
                    .ok_or(PublishError::InvalidPage("missing pinned window"))?
                    .position;
                if self.pin_id() != pin
                    || ticket.requested_pin.as_deref() != pin
                    || self.as_of() != Some(&page.as_of)
                    || incoming
                        .messages
                        .iter()
                        .any(|m| m.position >= before || m.position >= oldest)
                {
                    return Err(PublishError::InvalidPage("older page outside pinned range"));
                }
                self.window.prepend(incoming)?;
                let evicted_newest_count = self.window.trim_newest(self.limits);
                self.older = older;
                return Ok(WindowDelta::PrependedOlder {
                    added_count: count,
                    evicted_newest_count,
                    retained: self.retained(),
                });
            }
        };
        incoming.newer_trimmed = matches!(page.newer, PageEdge::More { .. });
        let evicted_newest_count = if let Some(hit) = around_item.as_deref() {
            let (evicted, shifted) = incoming.trim_around(self.limits, hit)?;
            if shifted && let Some(first) = incoming.messages.first() {
                older = OlderEdge::UnpinnedAround {
                    from: first.position,
                };
            }
            evicted
        } else {
            incoming.trim_newest(self.limits)
        };
        let resync = std::mem::take(live).replay(
            &mut incoming,
            &page.as_of,
            &mut older,
            self.limits,
            around_item.is_some(),
        )?;
        self.window = incoming;
        self.parts = LiveParts::default();
        self.pin_epoch = self.epoch;
        self.older = older;
        self.as_of = Some(page.as_of.clone());
        self.newest_too_large = false;
        if let Some(reason) = resync {
            self.resync(reason);
        } else {
            self.needs_fresh_cut = false;
            self.observation_lost = false;
        }
        Ok(WindowDelta::Replaced {
            as_of: page.as_of,
            retained: self.retained(),
            evicted_newest_count,
            hit_match: page.hit,
            hit_depth: page.hit_depth,
        })
    }

    fn invalidate(&mut self) {
        self.snapshot_received = false;
        self.running_turn_id = None;
        self.waiting_prompts.clear();
        self.unreadable_waiting = None;
        self.queue_paused = None;
        self.older = OlderEdge::Exhausted;
        self.parts = LiveParts::default();
        if let Some(live) = self.pending.as_mut().and_then(PendingPage::fresh_live) {
            *live = PendingLive::Stale;
        } else {
            self.pending = None;
        }
        self.needs_fresh_cut = true;
    }
    fn resync(&mut self, reason: &'static str) -> ObservationDelta {
        self.invalidate();
        ObservationDelta::NeedsFreshCut { reason }
    }

    pub fn apply_observation(
        &mut self,
        open_id: u64,
        obs: SessionObservation,
    ) -> Result<ObservationDelta, PublishError> {
        if open_id != self.open_id || self.revoked {
            return Ok(ObservationDelta::Ignored);
        }
        let delta = match obs {
            SessionObservation::History { cursor, record }
            | SessionObservation::Live { cursor, record } => {
                let delta = self.apply_event(record.event)?;
                if !self.needs_fresh_cut {
                    self.cursor = Some(cursor);
                }
                delta
            }
            SessionObservation::SnapshotEnd(cursor) => {
                self.observation_lost = false;
                self.snapshot_received = true;
                self.cursor = Some(cursor);
                ObservationDelta::SnapshotEnded { cursor }
            }
            SessionObservation::LivePiece { frame } => {
                if self.needs_fresh_cut
                    || matches!(
                        self.pending.as_ref().map(|p| &p.read),
                        Some(PendingRead::Fresh { .. })
                    )
                {
                    return Ok(ObservationDelta::Ignored);
                }
                self.parts
                    .apply(frame, self.limits.max_live_piece_bytes())
                    .unwrap_or_else(|reason| self.resync(reason))
            }
            SessionObservation::Gap { .. } => self.resync("observation gap"),
            SessionObservation::Ended(reason) => self.end_stream(reason),
            SessionObservation::Result { .. } => ObservationDelta::Ignored,
        };
        Ok(delta)
    }
}

#[cfg(test)]
#[path = "live_observation_test.rs"]
mod live_tests;
#[cfg(test)]
#[path = "session_notices_test.rs"]
mod notice_tests;
#[cfg(test)]
#[path = "session_projection_test.rs"]
mod tests;

mod stream_endings;

mod transcript_events;
