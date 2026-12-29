use super::*;
use crate::opencode_transport::tests::{get, send, setup};
use agentstudio_gateway_contract::observation_records::{OrderedRecord, TurnActivity};
use agentstudio_test_support::ManualLinkClock;
use std::sync::{Arc, atomic::Ordering};

#[tokio::test]
async fn refused_newest_keeps_one_follow_and_refreshes_on_a_real_message() {
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    backend.oversized_newest.store(true, Ordering::SeqCst);
    assert!(transport.refresh_sessions().await);
    assert!(transport.open_session("ses_demo").await);
    let page = "session/ses_demo/message";
    let refused = get(&transport, page).await;
    assert!(
        refused
            .to_string()
            .contains("The newest message is too large to show here.")
    );
    assert!(transport.with_projection(|p| p.approvals_fenced()).unwrap());
    let (feed, rx) = tokio::sync::mpsc::unbounded_channel();
    *backend.observation.lock().unwrap() = Some(
        stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (Ok(event), rx))
        })
        .boxed(),
    );
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut following = std::pin::pin!(transport.follow_sessions(updates));
    let mut poll = || assert!(futures_util::FutureExt::now_or_never(following.as_mut()).is_none());
    let cursor = |sequence| Cursor { epoch: 9, sequence };
    let live = |sequence, event| Event::Live {
        cursor: cursor(sequence),
        record: OrderedRecord { sequence, event },
    };
    feed.send(Event::SnapshotEnd(cursor(1))).unwrap();
    poll();
    assert!(backend.approval_calls.load(Ordering::SeqCst) > 0);
    assert!(!transport.with_projection(|p| p.approvals_fenced()).unwrap());
    let reply = send(
        &transport,
        "session/ses_demo/prompt",
        Some(json!({"text":"continue"})),
    )
    .await;
    assert_eq!(reply.status, 200);
    let message: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    assert_eq!(message["data"]["payload"]["text"], "continue");
    assert_eq!(backend.commands.lock().unwrap().len(), 1);
    feed.send(live(
        2,
        TranscriptEvent::TurnActivity {
            turn_id: "now".into(),
            activity: TurnActivity::Running,
        },
    ))
    .unwrap();
    poll();
    assert_eq!(
        transport.with_projection(|p| p.running_turn_id().map(str::to_owned)),
        Some(Some("now".into()))
    );
    clock.advance(Duration::from_secs(90));
    poll();
    assert!(transport.lost_at_ms().is_none());
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 1);
    assert!(!transport.take_history_replacement("ses_demo"));
    backend.oversized_newest.store(false, Ordering::SeqCst);
    backend.newest_order.store(2, Ordering::SeqCst);
    let item=serde_json::from_value(json!({"id":"m2","order":"2","firstSeenAtMs":10,"body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":"row","cut":false}}}})).unwrap();
    feed.send(live(3, TranscriptEvent::SessionItem { item }))
        .unwrap();
    poll();
    assert!(transport.take_history_replacement("ses_demo"));
    let next = get(&transport, page).await.to_string();
    assert!(
        next.contains("row") && !next.contains("too large"),
        "{next}"
    );
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 2);
    feed.send(live(
        4,
        TranscriptEvent::TurnActivity {
            turn_id: "now".into(),
            activity: TurnActivity::Ended,
        },
    ))
    .unwrap();
    poll();
    assert_eq!(
        transport.with_projection(|p| p.running_turn_id().is_some()),
        Some(false)
    );
    assert!(transport.lost_at_ms().is_none());
}
