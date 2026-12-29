use super::super::tests::submit;
use crate::fixture::fixture_session_source::FixtureSessionSource;
use serde_json::{Value, json};
use std::sync::Arc;
#[tokio::test]
async fn turn_boundaries_are_distinct_from_the_stop_or_close_receipt() {
    use agentstudio_gateway_contract::observation_records::{TranscriptEvent, TurnActivity};
    for action in ["closeSession", "archiveSession", "interruptTurn"] {
        let source = Arc::new(FixtureSessionSource::from_records(1, vec![]));
        source.enable_daily_driving();
        submit(
            &source,
            1,
            json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"start"}]}),
        )
        .await;
        assert!(source.publish_next_scripted_batch().unwrap());
        let (_, before) = source.snapshot().unwrap();
        let Some(TranscriptEvent::TurnActivity {
            turn_id,
            activity: TurnActivity::Running,
        }) = before.last().map(|r| &r.event)
        else {
            panic!("replacement did not start")
        };
        if action == "interruptTurn" {
            let (_, reply) = source
                .stop_daily_turn(Some(&json!({"targetTurnId":turn_id})))
                .unwrap();
            assert_eq!(reply["kind"], "stopRequested");
        } else {
            submit(&source, 2, json!({"kind":action})).await;
        }
        assert!(!source.daily_turn_running().unwrap());
        assert_eq!(
            source
                .snapshot()
                .unwrap()
                .1
                .iter()
                .filter(|r| matches!(r.event, TranscriptEvent::ReceiptStep))
                .count(),
            1
        );
        let (_, records) = source.snapshot().unwrap();
        let signals = records
            .iter()
            .filter_map(|r| match &r.event {
                TranscriptEvent::TurnActivity { activity, .. } => Some(activity),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            signals,
            [
                &TurnActivity::Running,
                &TurnActivity::Ended,
                &TurnActivity::Running,
                &TurnActivity::Ended
            ],
            "{action}"
        );
    }
}

#[tokio::test]
async fn live_claude_ends_the_submitted_turn_before_compact() {
    use crate::clock_tracker::TrackedClock;
    use agentstudio_gateway_contract::observation_records::{TranscriptEvent, TurnActivity};
    let mut data: Value = serde_json::from_str(include_str!(
        "../../../../scripts/verification/tui/live-claude.json"
    ))
    .unwrap();
    data["liveScript"][3]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"finishPrompt"}));
    let source = Arc::new(
        FixtureSessionSource::from_recorded_turns_json(
            &data.to_string(),
            Arc::new(TrackedClock::default()),
        )
        .unwrap(),
    );
    source.enable_daily_driving();
    submit(
        &source,
        1,
        json!({"kind":"autoPrompt","parts":[{"kind":"text","text":"Replay Claude"}]}),
    )
    .await;
    for _ in 0..4 {
        assert!(source.publish_next_scripted_batch().unwrap());
    }
    let records = source.snapshot().unwrap().1;
    let boundaries = records
        .into_iter()
        .filter_map(|r| match r.event {
            TranscriptEvent::TurnActivity { turn_id, activity } => Some((turn_id, activity)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let id = "01900000-0000-7000-8000-000000000001";
    assert_eq!(
        boundaries,
        [
            (id.to_owned(), TurnActivity::Running),
            (id.to_owned(), TurnActivity::Ended)
        ]
    );
    assert_eq!(
        submit(&source, 2, json!({"kind":"compactSession"})).await["kind"],
        "compactionStarted"
    );
}
