//! Apply one ordered record to the active attachment.
use super::{
    DecodedItem, LiveChange, ObservationDelta, OlderEdge, PageSelectorKind, PendingPage,
    PublishError, SessionProjection, TranscriptEvent, TurnActivity,
};

impl SessionProjection {
    pub fn account_event_revision(&self) -> u64 {
        self.account_event_revision
    }

    /// A renewal continues the same attachment, including its saved event numbering.
    pub fn continue_account_history(&mut self, previous: &Self) {
        if self.target != previous.target || self.open_id != previous.open_id || previous.revoked {
            return;
        }
        if self.account_event_revision == 0 {
            self.current_account_profile_id
                .clone_from(&previous.current_account_profile_id);
            // The return reads capabilities again. A pre-gap label must not mask that answer.
            self.current_account_label = None;
            self.account_switch_state
                .clone_from(&previous.account_switch_state);
            self.last_account_switch_outcome
                .clone_from(&previous.last_account_switch_outcome);
        }
        self.account_event_revision = previous
            .account_event_revision
            .saturating_add(self.account_event_revision);
    }

    pub(super) fn apply_event(
        &mut self,
        event: TranscriptEvent,
    ) -> Result<ObservationDelta, PublishError> {
        let mut ended_outcome = None;
        match event {
            TranscriptEvent::AccountStateChanged { payload } => {
                self.account_event_revision = self.account_event_revision.saturating_add(1);
                if payload.current_label.is_some()
                    || payload.current_profile_id != self.current_account_profile_id
                {
                    self.current_account_label = payload.current_label;
                }
                self.current_account_profile_id = payload.current_profile_id;
                self.account_switch_state = payload.switch_state;
                self.last_account_switch_outcome = payload.terminal_outcome;
                return Ok(ObservationDelta::AccountStateChanged);
            }
            TranscriptEvent::ApprovalsChanged => return Ok(ObservationDelta::ApprovalsChanged),
            TranscriptEvent::TurnBaseline { open_turn_id } => {
                if self.running_turn_id == open_turn_id && self.unobserved_turn.is_none() {
                    return Ok(ObservationDelta::Ignored);
                }
                self.running_turn_id = open_turn_id;
            }
            TranscriptEvent::TitleChanged { title } => {
                self.title = Some(title);
                return Ok(ObservationDelta::TitleChanged);
            }
            TranscriptEvent::QueueSnapshot {
                mut entries,
                paused,
                unreadable_waiting,
            } => {
                entries.sort_by_key(|entry| entry.order);
                self.waiting_prompts = entries;
                self.unreadable_waiting = unreadable_waiting;
                self.queue_paused = paused;
                return Ok(ObservationDelta::QueueChanged);
            }
            TranscriptEvent::TurnActivity {
                turn_id,
                activity: TurnActivity::Running,
            } => self.running_turn_id = Some(turn_id),
            TranscriptEvent::TurnActivity {
                turn_id,
                activity: TurnActivity::Ended,
            } => {
                if self
                    .running_turn_id
                    .as_ref()
                    .or(self.unobserved_turn.as_ref())
                    != Some(&turn_id)
                {
                    return Ok(ObservationDelta::Ignored);
                }
                self.running_turn_id = None;
            }
            TranscriptEvent::TurnStarted { turn_id, .. } => self.running_turn_id = Some(turn_id),
            TranscriptEvent::TurnEnded { turn_id, outcome } => {
                if self
                    .running_turn_id
                    .as_ref()
                    .or(self.unobserved_turn.as_ref())
                    .is_some_and(|id| id != &turn_id)
                {
                    return Ok(ObservationDelta::Ignored);
                }
                self.running_turn_id = None;
                ended_outcome = Some(outcome);
            }
            TranscriptEvent::ResyncRequired { .. } => return Ok(self.resync("resync required")),
            TranscriptEvent::ReceiptStep
            | TranscriptEvent::ItemStarted { .. }
            | TranscriptEvent::ItemCompleted { .. }
            | TranscriptEvent::ItemUpdated { .. } => return Ok(ObservationDelta::Ignored),
            TranscriptEvent::SessionItem { .. }
                if self.newest_too_large && self.pending.is_none() =>
            {
                return Ok(ObservationDelta::Ignored);
            }
            TranscriptEvent::SessionItem { item } => {
                if let Some(live) = self.pending.as_mut().and_then(PendingPage::fresh_live) {
                    live.push(DecodedItem::decode(&item)?, self.limits);
                    return Ok(ObservationDelta::Ignored);
                }
                let Some(as_of) = &self.as_of else {
                    return Ok(self.resync("live item before initial cut"));
                };
                if self.needs_fresh_cut {
                    return Ok(ObservationDelta::Ignored);
                }
                let decoded = DecodedItem::decode(&item)?;
                let usage_only = matches!(decoded.item, crate::ProjectedItem::Usage { .. });
                let id = decoded.item.item_id().to_owned();
                let change = self.window.apply(decoded, as_of.into(), self.limits)?;
                self.parts.remove(&id);
                return Ok(match change {
                    LiveChange::OutsideOlder => ObservationDelta::Ignored,
                    LiveChange::OutsideNewer => ObservationDelta::UnseenNewerActivity,
                    LiveChange::Missing => self.resync("in-range live item absent from window"),
                    LiveChange::TooLarge => self.resync("live message exceeds retained bytes"),
                    LiveChange::Applied { stable_id, evicted } => {
                        if evicted > 0
                            && let Some(first) = self.messages().first()
                        {
                            self.older = OlderEdge::LiveEvicted {
                                oldest_retained: first.position,
                            };
                            self.pending
                                .take_if(|p| p.ticket.selector_kind == PageSelectorKind::OlderThan);
                        }
                        ObservationDelta::ItemApplied {
                            usage_only,
                            message_stable_id: stable_id,
                            evicted_oldest_count: evicted,
                            retained: self.retained(),
                        }
                    }
                });
            }
        }
        self.unobserved_turn = None;
        Ok(ObservationDelta::RunningTurnChanged {
            running_turn_id: self.running_turn_id.clone(),
            ended_outcome,
        })
    }
}
