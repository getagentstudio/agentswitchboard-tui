use super::{
    Arc, Cursor, Duration, EndReason, Event, ManualLinkClock, StreamExt, open, setup, stream,
};

#[tokio::test]
async fn short_lived_returns_do_not_reset_the_retry_delay() {
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(transport.follow_sessions(updates));
    *backend.observation.lock().unwrap() =
        Some(stream::iter([Ok(Event::Ended(EndReason::Lost))]).boxed());
    assert!(futures_util::poll!(&mut task).is_pending());
    for seconds in [1, 2, 4, 8, 16, 30, 30] {
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        let follow = stream::unfold(receive, |mut receive| async move {
            receive.recv().await.map(|e| (Ok(e), receive))
        });
        *backend.observation.lock().unwrap() = Some(follow.boxed());
        send.send(Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        }))
        .unwrap();
        clock.advance(Duration::from_millis(seconds * 1000 - 1));
        assert!(futures_util::poll!(&mut task).is_pending());
        assert!(
            backend.observation.lock().unwrap().is_some(),
            "dial before {seconds} seconds"
        );
        clock.advance(Duration::from_millis(1));
        assert!(futures_util::poll!(&mut task).is_pending());
        assert!(transport.connection().live());
        send.send(Event::Ended(EndReason::Lost)).unwrap();
        assert!(futures_util::poll!(&mut task).is_pending());
        assert!(!transport.connection().live());
    }
}
