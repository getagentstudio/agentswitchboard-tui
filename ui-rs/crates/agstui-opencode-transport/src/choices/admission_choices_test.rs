use super::{AGY_PLAN, Backend, SwitchboardTransport, driver, send, setup_with_backend};
use crate::opencode_transport::tests::{get, open};
use agentstudio_gateway_contract::observation_records::{
    Cursor, OrderedRecord, SessionObservation, TranscriptEvent, TurnActivity,
};
use agentstudio_test_support::ManualLinkClock;
use serde_json::json;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

async fn refused_start() -> (SwitchboardTransport, Arc<Backend>, Arc<ManualLinkClock>) {
    let mut backend = driver();
    backend.create_child = true;
    backend.endpoint_id = Some(AGY_PLAN.endpoint());
    backend.start_options = Some(AGY_PLAN.options(false));
    backend.capability_ending = Some("refused");
    let caps = backend.catalog.as_mut().unwrap();
    caps.agent_program = AGY_PLAN.program;
    caps.models =
        serde_json::from_value(AGY_PLAN.options(false)["agents"][0]["models"].clone()).unwrap();
    caps.current.model = Some(AGY_PLAN.model.into());
    caps.current.mode = Some("plan".into());
    let (mut t, b) = setup_with_backend(backend);
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    assert!(t.refresh_sessions().await);
    let body = json!({"id":"ses_local","agent":AGY_PLAN.label,"model":AGY_PLAN.model_ref()});
    assert_eq!(send(&t, "session", Some(body)).await.status, 200);
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        send(
            &t,
            "session/ses_local/prompt",
            Some(json!({"text":"Hello"}))
        )
        .await
        .status,
        200
    );
    assert!(!t.has_home_retry());
    assert!(t.complete_navigation("ses_1"));
    (t, b, clock)
}

async fn assert_live_plan(t: &SwitchboardTransport) {
    let info = get(t, "session/ses_1").await;
    assert_eq!(info["data"]["agent"], AGY_PLAN.label);
    assert_eq!(info["data"]["model"]["id"], AGY_PLAN.model);
    let models = get(t, "model").await;
    assert!(
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model["name"] == AGY_PLAN.name)
    );
    assert_eq!(get(t, "provider").await["data"][0]["name"], "");
    assert_eq!(t.catalog_notice(), None);
}

#[tokio::test]
async fn admission_choices_retry_survives_the_first_prompt() {
    let (t, b, clock) = refused_start().await;
    let task = t
        .lock()
        .selection
        .choices_retry
        .take()
        .expect("refused creation schedules a read");
    *b.catalog_override.lock().unwrap() = b.catalog.clone();
    clock.advance(Duration::from_millis(999));
    tokio::task::yield_now().await;
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 1);
    clock.advance(Duration::from_millis(1));
    task.await.unwrap();
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 2);
    assert_live_plan(&t).await;
}

#[tokio::test]
async fn admission_choices_existing_refusal_does_not_schedule_retry() {
    let mut backend = driver();
    backend.endpoint_id = Some("claude-local");
    backend.capability_ending = Some("refused");
    let (t, b) = setup_with_backend(backend);
    open(&t).await;
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        t.catalog_notice().as_deref(),
        Some(agstui_projection::router_reason_words::CHOICES_REFUSED)
    );
    assert!(t.lock().selection.choices_retry.is_none());
}

#[tokio::test]
async fn admission_choices_exhaustion_still_heals_on_turn_end() {
    let (t, b, clock) = refused_start().await;
    let task = t
        .lock()
        .selection
        .choices_retry
        .take()
        .expect("initial refusal should retry");
    for (index, delay) in [1, 2, 4, 8].into_iter().enumerate() {
        clock.advance(Duration::from_secs(delay));
        tokio::task::yield_now().await;
        assert_eq!(b.catalog_reads.load(Ordering::SeqCst), index + 2);
    }
    assert!(task.is_finished());
    task.await.unwrap();
    assert_eq!(
        t.catalog_notice().as_deref(),
        Some(agstui_projection::router_reason_words::CHOICES_REFUSED)
    );
    get(&t, "session/ses_1/message").await;
    let generation = t.lock().generation;
    let cursor = |sequence| Cursor { epoch: 9, sequence };
    t.apply_event(generation, SessionObservation::SnapshotEnd(cursor(1)))
        .unwrap();
    let turn = |sequence, activity| {
        t.apply_event(
            generation,
            SessionObservation::Live {
                cursor: cursor(sequence),
                record: OrderedRecord {
                    sequence,
                    event: TranscriptEvent::TurnActivity {
                        turn_id: "now".into(),
                        activity,
                    },
                },
            },
        )
        .unwrap()
    };
    turn(2, TurnActivity::Running);
    tokio::task::yield_now().await;
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 6);
    assert!(t.lock().selection.choices_retry.is_none());
    *b.catalog_override.lock().unwrap() = b.catalog.clone();
    turn(3, TurnActivity::Ended);
    tokio::task::yield_now().await;
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 7);
    assert_live_plan(&t).await;
}

#[tokio::test]
async fn admission_choices_scheduled_read_cannot_follow_focus_home() {
    let (t, b, clock) = refused_start().await;
    assert!(t.lock().selection.choices_retry.is_some());
    t.show_home();
    assert!(t.lock().selection.choices_retry.is_none());
    clock.advance(Duration::from_secs(15));
    tokio::task::yield_now().await;
    assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 1);
    assert!(t.lock().selection.current.is_none());
}
