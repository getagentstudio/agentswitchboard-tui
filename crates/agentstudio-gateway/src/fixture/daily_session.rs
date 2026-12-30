use super::super::OrderedRecord;
use super::{Cursor, FixtureSessionSource, FixtureUpdate, SessionSourceError, Value, json};
use agentstudio_gateway_contract::observation_records::{
    QueuePauseReason, TranscriptEvent, TurnActivity, WaitingPromptState, WaitingPromptSummary,
};
use agentstudio_gateway_core::remote::link_follow_observations::saved_signal;
use std::num::NonZeroU32;
use switchboard_session_payloads::{SessionEventPayload, TurnState};

fn turn_signal(id: &str, state: TurnState) -> Result<TranscriptEvent, SessionSourceError> {
    saved_signal(SessionEventPayload::TurnChanged {
        turn_id: id.parse().map_err(|_| SessionSourceError::Unavailable)?,
        state,
        outcome: None,
    })
    .ok_or(SessionSourceError::Unavailable)
}

#[derive(Default)]
pub(super) struct DailySession {
    title: Option<String>,
    turn: Option<String>,
    pause: Option<QueuePauseReason>,
}

#[cfg(any(test, feature = "fixture-gateway"))]
impl DailySession {
    pub(super) fn end_turn(
        &mut self,
        source: &FixtureSessionSource,
    ) -> Result<(), SessionSourceError> {
        if let Some(id) = self.turn.take() {
            source.append_event(1, turn_signal(&id, TurnState::Ended)?)?;
        }
        Ok(())
    }
}

impl FixtureSessionSource {
    pub(in crate::fixture) fn append_event(
        &self,
        sequence_step: u64,
        event: TranscriptEvent,
    ) -> Result<Cursor, SessionSourceError> {
        let step = sequence_step.max(1);
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        state.cursor.sequence = state
            .cursor
            .sequence
            .checked_add(step)
            .ok_or(SessionSourceError::Unavailable)?;
        let cursor = state.cursor;
        let record = OrderedRecord {
            sequence: cursor.sequence,
            event,
        };
        state.retained.push(record.clone());
        let _ = self.live.send(FixtureUpdate::Item { cursor, record });
        eprintln!(
            "fixture-published epoch={} sequence={}",
            cursor.epoch, cursor.sequence
        );
        Ok(cursor)
    }

    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(in crate::fixture) fn enable_daily_driving(&self) {
        *self
            .driving
            .daily
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(DailySession::default());
    }
    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(in crate::fixture) fn daily_title(&self) -> String {
        self.driving
            .daily
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|d| d.title.clone())
            .unwrap_or_else(|| "Daily fixture".into())
    }
    fn daily(&self) -> Result<std::sync::MutexGuard<'_, Option<DailySession>>, SessionSourceError> {
        self.driving
            .daily
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)
    }
    pub(super) fn daily_enabled(&self) -> Result<bool, SessionSourceError> {
        Ok(self.daily()?.is_some())
    }

    #[cfg(any(test, feature = "fixture-gateway"))]
    pub(super) fn daily_turn_running(&self) -> Result<bool, SessionSourceError> {
        Ok(self
            .daily()?
            .as_ref()
            .is_some_and(|session| session.turn.is_some()))
    }

    pub(super) fn publish_queue(&self) -> Result<Cursor, SessionSourceError> {
        let paused = self.daily()?.as_ref().and_then(|s| s.pause);
        let waiting = self
            .driving
            .waiting
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        let entries = waiting
            .iter()
            .enumerate()
            .map(|(i, (id, p))| {
                Ok(WaitingPromptSummary {
                    entry_id: id.clone(),
                    reason: match paused {
                        Some(QueuePauseReason::Restart) => Some("restarted".into()),
                        Some(QueuePauseReason::UserInterrupt) => Some("stopped".into()),
                        Some(QueuePauseReason::AuthorityUnavailable) => {
                            Some("centralUnavailable".into())
                        }
                        Some(QueuePauseReason::Unspecified) => None,
                        None => Some("turnRunning".into()),
                    },
                    version: NonZeroU32::new(p.version).ok_or(SessionSourceError::Unavailable)?,
                    order: NonZeroU32::try_from(
                        u32::try_from(i + 1).map_err(|_| SessionSourceError::Unavailable)?,
                    )
                    .map_err(|_| SessionSourceError::Unavailable)?,
                    preview: p.display.chars().take(80).collect(),
                    state: if paused.is_some() {
                        WaitingPromptState::Paused
                    } else {
                        WaitingPromptState::Queued
                    },
                })
            })
            .collect::<Result<Vec<_>, SessionSourceError>>()?;
        self.append_event(
            1,
            TranscriptEvent::QueueSnapshot {
                entries,
                paused,
                unreadable_waiting: None,
            },
        )
    }

    pub(in crate::fixture) fn finish_scripted_prompt(&self) -> Result<(), SessionSourceError> {
        let mut daily = self.daily()?;
        let session = daily.as_mut().ok_or(SessionSourceError::Unavailable)?;
        let turn = session.turn.take().ok_or(SessionSourceError::Unavailable)?;
        self.append_event(1, turn_signal(&turn, TurnState::Ended)?)?;
        Ok(())
    }

    pub(in crate::fixture) fn publish_signal(
        &self,
        payload: SessionEventPayload,
    ) -> Result<(), SessionSourceError> {
        let event = saved_signal(payload).ok_or(SessionSourceError::Unavailable)?;
        let mut daily = self.daily()?;
        if let Some(session) = daily.as_mut() {
            match &event {
                TranscriptEvent::TurnActivity {
                    turn_id,
                    activity: TurnActivity::Running,
                } => session.turn = Some(turn_id.clone()),
                TranscriptEvent::TurnActivity {
                    turn_id,
                    activity: TurnActivity::Ended,
                }
                | TranscriptEvent::TurnEnded { turn_id, .. }
                    if session.turn.as_ref() == Some(turn_id) =>
                {
                    session.turn = None
                }
                _ => {}
            }
        }
        self.append_event(1, event)?;
        Ok(())
    }

    pub(in crate::fixture) fn start_daily_turn(&self, id: &str) -> Result<(), SessionSourceError> {
        if let Some(session) = self.daily()?.as_mut() {
            session.turn = Some(id.into());
            self.append_event(1, turn_signal(id, TurnState::Running)?)?;
        }
        Ok(())
    }

    // SIGUSR1 with queued prompts simulates a
    // restart. With no waiting prompts it advances the text script first.
    pub(in crate::fixture) fn publish_daily_transition(&self) -> Result<bool, SessionSourceError> {
        let mut daily = self.daily()?;
        let Some(session) = daily.as_mut() else {
            return Ok(false);
        };
        if !self
            .driving
            .waiting
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?
            .is_empty()
        {
            session.pause = Some(QueuePauseReason::Restart);
            drop(daily);
            self.publish_queue()?;
        } else if !self
            .live_script
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?
            .is_empty()
        {
            return Ok(false);
        } else if let Some(previous) = session.turn.take() {
            self.append_event(1, turn_signal(&previous, TurnState::Ended)?)?;
            let next = "01900000-0000-7000-8000-000000000099";
            session.turn = Some(next.into());
            self.append_event(1, turn_signal(next, TurnState::Running)?)?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn stop_daily_turn(
        &self,
        action: Option<&Value>,
    ) -> Result<(Cursor, Value), SessionSourceError> {
        let mut daily = self.daily()?;
        let session = daily.as_mut().ok_or(SessionSourceError::Unavailable)?;
        let turn = action
            .and_then(|a| a.get("targetTurnId"))
            .and_then(Value::as_str);
        if turn.is_none() || turn != session.turn.as_deref() {
            return self.refuse_fixture("turnChanged");
        }
        let turn_id = session.turn.take().ok_or(SessionSourceError::Unavailable)?;
        let cursor = self.append_event(1, TranscriptEvent::ReceiptStep)?;
        self.append_event(1, turn_signal(&turn_id, TurnState::Interrupted)?)?;
        session.pause = Some(QueuePauseReason::UserInterrupt);
        drop(daily);
        self.publish_queue()?;
        eprintln!("fixture-interrupted turn={turn_id}");
        Ok((
            cursor,
            json!({"kind":"stopRequested","eventNumber":cursor.sequence,"turnId":turn_id}),
        ))
    }

    pub(super) fn resume_fixture(&self) -> Result<(Cursor, Value), SessionSourceError> {
        if let Some(session) = self.daily()?.as_mut() {
            session.pause = None
        }
        let cursor = self.publish_queue()?;
        Ok((
            cursor,
            json!({"kind":"queueChanged","change":{"kind":"resumed"},"eventNumber":cursor.sequence}),
        ))
    }
    pub(super) fn rename_fixture(
        &self,
        action: Option<&Value>,
    ) -> Result<(Cursor, Value), SessionSourceError> {
        let Some(title) = action
            .and_then(|a| a.get("title"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return self.refuse_fixture("invalidTitle");
        };
        if let Some(session) = self.daily()?.as_mut() {
            session.title = Some(title.into())
        }
        let cursor = self.append_event(
            1,
            TranscriptEvent::TitleChanged {
                title: title.into(),
            },
        )?;
        Ok((
            cursor,
            json!({"kind":"renamed","eventNumber":cursor.sequence,"title":title}),
        ))
    }
    pub(super) fn refuse_fixture(
        &self,
        reason: &str,
    ) -> Result<(Cursor, Value), SessionSourceError> {
        // A refused receipt advances the log without adding a message.
        let mut state = self
            .state
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        state.cursor.sequence = state
            .cursor
            .sequence
            .checked_add(1)
            .ok_or(SessionSourceError::Unavailable)?;
        let cursor = state.cursor;
        let record = OrderedRecord {
            sequence: cursor.sequence,
            event: TranscriptEvent::ReceiptStep,
        };
        state.retained.push(record.clone());
        let _ = self.live.send(FixtureUpdate::Item { cursor, record });
        eprintln!(
            "fixture-refused reason={reason} receipt={}",
            cursor.sequence
        );
        Ok((
            cursor,
            json!({"kind":"refused","reason":reason,"eventNumber":cursor.sequence}),
        ))
    }
}

#[cfg(test)]
#[path = "daily_session_test.rs"]
mod tests;

impl FixtureSessionSource {
    pub(in crate::fixture) async fn fixture_activity(
        &self,
        target: &agentstudio_gateway_contract::session_contract::SessionRef,
    ) -> agentstudio_gateway_contract::session_activity::Activity {
        use agentstudio_gateway_contract::session_activity::Activity;
        use agentstudio_gateway_core::approvals::session_approval_source::SessionApprovalSource;
        let Ok(chat) = self.session_named(target) else {
            return Activity::Unknown;
        };
        let Ok(turn) = chat
            .daily()
            .map(|daily| daily.as_ref().and_then(|s| s.turn.clone()))
        else {
            return Activity::Unknown;
        };
        let Some(turn_id) = turn else {
            return Activity::Idle;
        };
        let Ok(requests) = self.scripted_approvals.list_waiting_approvals(target).await else {
            return Activity::Unknown;
        };
        Activity::Running {
            turn_id,
            waiting: u8::try_from(requests.len().min(99)).ok(),
        }
    }
}
