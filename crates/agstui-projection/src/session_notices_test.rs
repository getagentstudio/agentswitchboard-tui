use super::*;
use crate::fixtures::{loaded, page, reply};
use agentstudio_gateway_contract::observation_records::{OrderedRecord, WaitingPromptState};
use std::num::NonZeroU32;

fn live_notice(sequence: u64, event: TranscriptEvent) -> SessionObservation {
    SessionObservation::Live {
        cursor: Cursor { epoch: 1, sequence },
        record: OrderedRecord { sequence, event },
    }
}

fn paused_session() -> SessionProjection {
    let mut projection = loaded(Default::default(), page(1, vec![]));
    let entry = |order: u32| WaitingPromptSummary {
        entry_id: format!("01900000-0000-7000-8000-{order:012x}"),
        order: NonZeroU32::new(order).unwrap(),
        version: NonZeroU32::MIN,
        state: WaitingPromptState::Paused,
        preview: format!("draft {order}"),
    };
    let snapshot = TranscriptEvent::QueueSnapshot {
        entries: vec![entry(2), entry(1)],
        paused: Some(QueuePauseReason::Unspecified),
    };
    projection
        .apply_observation(1, live_notice(1, snapshot))
        .unwrap();
    assert_eq!(projection.waiting_prompts().len(), 2);
    assert_eq!(
        projection.queue_paused(),
        Some(QueuePauseReason::Unspecified)
    );
    projection
}

#[test]
fn title_and_ordered_queue_are_cleared_on_revocation() {
    let mut projection = paused_session();
    let change = TranscriptEvent::TitleChanged {
        title: "New title".into(),
    };
    projection
        .apply_observation(1, live_notice(2, change))
        .unwrap();
    assert_eq!(projection.title(), Some("New title"));
    let previews: Vec<_> = projection
        .waiting_prompts()
        .iter()
        .map(|e| e.preview.as_str())
        .collect();
    assert_eq!(previews, ["draft 1", "draft 2"]);

    projection
        .apply_observation(1, SessionObservation::Ended(EndReason::NotAdmitted))
        .unwrap();
    assert!(projection.revoked());
    assert_eq!(projection.title(), None);
    assert!(projection.waiting_prompts().is_empty());
    assert_eq!(projection.queue_paused(), None);
}

#[test]
fn invalidation_drops_the_queue_before_an_empty_reload() {
    for invalidation in [
        SessionObservation::Ended(EndReason::StartAgain),
        live_notice(2, TranscriptEvent::ResyncRequired { replay_epoch: 2 }),
    ] {
        let mut projection = paused_session();
        projection.apply_observation(1, invalidation).unwrap();
        assert!(projection.needs_fresh_cut());
        assert!(projection.waiting_prompts().is_empty());
        assert_eq!(projection.queue_paused(), None);

        let (ticket, _) = projection.refresh_newest();
        projection.publish(ticket, reply(page(1, vec![]))).unwrap();
        assert!(!projection.needs_fresh_cut());
        assert!(projection.waiting_prompts().is_empty());
        assert_eq!(projection.queue_paused(), None);
    }
}

#[test]
fn late_end_of_a_different_turn_cannot_clear_the_running_turn() {
    let mut projection = loaded(Default::default(), page(1, vec![]));
    let activity = |turn: &str, activity| TranscriptEvent::TurnActivity {
        turn_id: turn.into(),
        activity,
    };
    projection
        .apply_observation(1, live_notice(1, activity("turn-b", TurnActivity::Running)))
        .unwrap();
    let delta = projection
        .apply_observation(1, live_notice(2, activity("turn-a", TurnActivity::Ended)))
        .unwrap();
    assert_eq!(delta, ObservationDelta::Ignored);
    assert_eq!(projection.running_turn_id(), Some("turn-b"));
    projection
        .apply_observation(1, live_notice(3, activity("turn-b", TurnActivity::Ended)))
        .unwrap();
    assert_eq!(projection.running_turn_id(), None);
}
