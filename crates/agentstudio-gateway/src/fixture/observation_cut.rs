//! The retained state and subscription are read under the same lock.
use super::{
    Cursor, FixtureState, OBSERVE_HISTORY_LIMIT, ObserveArguments, OrderedRecord,
    SessionObservation, SessionSourceError, TranscriptEvent, items_as_of,
};
use agentstudio_gateway_contract::observation_records::TurnActivity;

impl FixtureState {
    pub(super) fn observation_cut(
        &self,
        request: &ObserveArguments,
    ) -> Result<Vec<(Cursor, SessionObservation)>, SessionSourceError> {
        let mut open_turn_id = None;
        let mut queue = None;
        for record in &self.retained {
            match &record.event {
                TranscriptEvent::TurnBaseline { open_turn_id: open } => {
                    open_turn_id.clone_from(open)
                }
                TranscriptEvent::TurnStarted { turn_id, .. }
                | TranscriptEvent::TurnActivity {
                    turn_id,
                    activity: TurnActivity::Running,
                } => open_turn_id = Some(turn_id.clone()),
                TranscriptEvent::TurnEnded { turn_id, .. }
                | TranscriptEvent::TurnActivity {
                    turn_id,
                    activity: TurnActivity::Ended,
                } if open_turn_id.as_ref() == Some(turn_id) => open_turn_id = None,
                TranscriptEvent::QueueSnapshot {
                    entries,
                    unreadable_waiting,
                    ..
                } => {
                    queue = (!entries.is_empty() || unreadable_waiting.is_some())
                        .then_some(&record.event);
                }
                _ => {}
            }
        }
        let mut items = items_as_of(&self.retained, self.cursor.sequence);
        items.retain(|item| request.after_sequence.is_none_or(|cut| item.revision > cut));
        // A synthetic over-limit item can exercise page refusal but cannot be
        // encoded on the follow. Send the contiguous suffix that fits, then
        // the real turn baseline and cut. Never truncate a history item.
        let keep = items
            .iter()
            .rev()
            .take(OBSERVE_HISTORY_LIMIT)
            .take_while(|saved| {
                saved.item.byte_len()
                    < agentstudio_gateway_contract::local_gateway_wire::MAX_ITEM_FRAME_BYTES
            })
            .count();
        let mut result = Vec::with_capacity(keep + 3);
        let mut cursor = self.cursor;
        // Item place and revision may differ. Number this observation in
        // page order, ending its item prefix at the saved head.
        cursor.sequence = cursor
            .sequence
            .saturating_sub(u64::try_from(keep).unwrap_or(u64::MAX));
        let history = items
            .into_iter()
            .rev()
            .take(keep)
            .rev()
            .map(|saved| TranscriptEvent::SessionItem { item: saved.item })
            .chain([TranscriptEvent::TurnBaseline { open_turn_id }]);
        for event in history {
            cursor.sequence = cursor
                .sequence
                .checked_add(1)
                .ok_or(SessionSourceError::Unavailable)?;
            let record = OrderedRecord {
                sequence: cursor.sequence,
                event,
            };
            result.push((cursor, SessionObservation::History { cursor, record }));
        }
        result.push((cursor, SessionObservation::SnapshotEnd(cursor)));
        if let Some(event) = queue {
            cursor.sequence = cursor
                .sequence
                .checked_add(1)
                .ok_or(SessionSourceError::Unavailable)?;
            let record = OrderedRecord {
                sequence: cursor.sequence,
                event: event.clone(),
            };
            result.push((cursor, SessionObservation::Live { cursor, record }));
        }
        Ok(result)
    }
}
