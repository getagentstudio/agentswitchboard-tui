use super::*;
#[tokio::test]
async fn reconnect_keeps_search_window_while_new_rows_arrive() {
    use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, SearchHitRef};
    let (t, b) = setup();
    b.newest_order.store(10, SeqCst);
    assert!(t.refresh_sessions().await);
    assert!(t.open_session("ses_demo").await);
    let target = t.lock().focused.clone().unwrap();
    crate::opencode_transport::tests::get(&t, "session/ses_demo/message").await;
    crate::SearchJump::Around(SearchHitRef {
        history_id: "h".into(),
        item_id: "m10".into(),
        place: DecimalPosition(10),
        revision: DecimalPosition(1),
    })
    .open(&t, &target)
    .await
    .unwrap();
    crate::opencode_transport::tests::get(&t, "session/ses_demo/message").await;
    let window = || {
        t.with_projection(|p| {
            assert!(p.newer_trimmed());
            p.messages().to_vec()
        })
        .unwrap()
    };
    let before = window();
    let generation = t.lock().generation;
    t.apply_event(generation, Event::Ended(EndReason::Lost))
        .unwrap();
    b.newest_order.store(20, SeqCst);
    let (_tx, mut stream) = follow(true);
    t.restore_follow(generation, &target, &mut stream, &Arc::default(), None)
        .await
        .unwrap();
    assert!(!t.take_history_replacement("ses_demo"));
    assert_eq!(window(), before);
    assert_eq!(
        t.with_projection(|p| p.running_turn_id().map(str::to_owned))
            .flatten()
            .as_deref(),
        Some("returned")
    );
}

#[tokio::test]
async fn lost_during_change_returns_unconfirmed_and_recovers_after_the_write() {
    use crate::opencode_transport::tests::{send, setup_with_backend};
    let mut peer = crate::session_settings::tests::driver();
    peer.settings_gate = Some(Notify::new());
    let (t, b) = setup_with_backend(peer);
    open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    let generation = t.lock().generation;
    t.pick_mode("ses_demo", "Claude · Plan");
    let model = || {
        send(
            &t,
            "session/ses_demo/model",
            Some(json!({"model":{"providerID":"claude","id":"a"}})),
        )
    };
    assert_eq!(
        send(
            &t,
            "session/ses_demo/agent",
            Some(json!({"agent":"Claude · Plan"}))
        )
        .await
        .status,
        204
    );
    let mut change = std::pin::pin!(model());
    assert!(poll!(&mut change).is_pending());
    t.apply_event(generation, Event::Ended(EndReason::Lost))
        .unwrap();
    assert!(matches!(poll!(&mut change),std::task::Poll::Ready(r) if r.status==400));
    assert_eq!(t.mode_wait_line(), Some("Mode not confirmed"));
    let (_tx, mut stream) = follow(false);
    t.restore_follow(generation, &target, &mut stream, &Arc::default(), None)
        .await
        .unwrap();
    tokio::task::yield_now().await;
    let mut retry = std::pin::pin!(model());
    assert!(poll!(&mut retry).is_pending());
    let mut caps = b.catalog.clone().unwrap();
    caps.current.mode = Some("plan".into());
    *b.catalog_override.lock().unwrap() = Some(caps);
    b.settings_gate.as_ref().unwrap().notify_one();
    tokio::task::yield_now().await;
    assert!(matches!(poll!(&mut retry),std::task::Poll::Ready(r) if r.status==400));
    assert_eq!(t.mode_wait_line(), None);
    assert_eq!(
        t.lock()
            .selection
            .current
            .as_ref()
            .unwrap()
            .1
            .current
            .mode
            .as_deref(),
        Some("plan")
    );
    assert!(b.commands.lock().unwrap().is_empty());
}
