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
        reason: Some("restarted".into()),
        entry_id: format!("01900000-0000-7000-8000-{order:012x}"),
        order: NonZeroU32::new(order).unwrap(),
        version: NonZeroU32::MIN,
        state: WaitingPromptState::Paused,
        preview: format!("draft {order}"),
    };
    let snapshot = TranscriptEvent::QueueSnapshot {
        unreadable_waiting: NonZeroU32::new(1),
        entries: vec![entry(2), entry(1)],
        paused: Some(QueuePauseReason::Unspecified),
    };
    projection
        .apply_observation(1, live_notice(1, snapshot))
        .unwrap();
    assert_eq!(projection.unreadable_waiting, NonZeroU32::new(1));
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
    assert!(projection.unreadable_waiting.is_none());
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
        assert!(projection.unreadable_waiting.is_none());
        assert!(projection.waiting_prompts().is_empty());
        assert_eq!(projection.queue_paused(), None);

        let (ticket, _) = projection.refresh_newest();
        projection.publish(ticket, reply(page(1, vec![]))).unwrap();
        assert!(!projection.needs_fresh_cut());
        assert!(projection.unreadable_waiting.is_none());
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

#[test]
fn only_a_turn_ended_record_reports_how_the_running_turn_ended() {
    use agentstudio_gateway_contract::observation_records::{StopReason, TurnOutcome};
    let mut projection = loaded(Default::default(), page(1, vec![]));
    let started = TranscriptEvent::TurnStarted {
        turn_id: "turn-a".into(),
        input_id: "input-a".into(),
    };
    assert_eq!(
        projection
            .apply_observation(1, live_notice(1, started))
            .unwrap(),
        ObservationDelta::RunningTurnChanged {
            running_turn_id: Some("turn-a".into()),
            ended_outcome: None,
        }
    );
    let cancelled = TurnOutcome::Ended {
        stop_reason: StopReason::Cancelled,
        local_cause: None,
    };
    let ended = TranscriptEvent::TurnEnded {
        turn_id: "turn-a".into(),
        outcome: cancelled.clone(),
    };
    assert_eq!(
        projection
            .apply_observation(1, live_notice(2, ended))
            .unwrap(),
        ObservationDelta::RunningTurnChanged {
            running_turn_id: None,
            ended_outcome: Some(cancelled),
        }
    );
    let running = TranscriptEvent::TurnActivity {
        turn_id: "turn-b".into(),
        activity: TurnActivity::Running,
    };
    projection
        .apply_observation(1, live_notice(3, running))
        .unwrap();
    let activity_end = TranscriptEvent::TurnActivity {
        turn_id: "turn-b".into(),
        activity: TurnActivity::Ended,
    };
    assert_eq!(
        projection
            .apply_observation(1, live_notice(4, activity_end))
            .unwrap(),
        ObservationDelta::RunningTurnChanged {
            running_turn_id: None,
            ended_outcome: None,
        }
    );
}
