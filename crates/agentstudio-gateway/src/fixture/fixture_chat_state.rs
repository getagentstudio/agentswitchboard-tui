use super::{Cursor, FixtureSessionSource, SessionSourceError, Value, json};
use agentstudio_gateway_contract::observation_records::TranscriptEvent;
use std::sync::atomic::Ordering;
impl FixtureSessionSource {
    pub(in crate::fixture) fn closed(&self) -> bool {
        self.driving.closed.load(Ordering::Acquire)
    }
    pub(super) fn change_chat_state(
        &self,
        kind: &str,
    ) -> Result<(Cursor, Value), SessionSourceError> {
        if self.archived() {
            return self.refuse_fixture("sessionClosed");
        }
        let mut daily = self
            .driving
            .daily
            .lock()
            .map_err(|_| SessionSourceError::Unavailable)?;
        if kind != "reopenSession"
            && let Some(session) = daily.as_mut()
        {
            session.end_turn(self)?;
        }
        let cursor = self.append_event(1, TranscriptEvent::ReceiptStep)?;
        let ending = match kind {
            "archiveSession" => {
                self.driving.archived.store(true, Ordering::Release);
                "archived"
            }
            "reopenSession" => {
                self.driving.closed.store(false, Ordering::Release);
                "reopened"
            }
            _ => {
                self.driving.closed.store(true, Ordering::Release);
                let _ = self.live.send(super::super::FixtureUpdate::LinkLost);
                "closed"
            }
        };
        Ok((cursor, json!({"kind":ending,"eventNumber":cursor.sequence})))
    }
}
