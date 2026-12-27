use super::*;
use crate::opencode_transport::tests::{open, setup};
use agentstudio_test_support::ManualLinkClock;
use std::sync::Arc;

#[tokio::test]
async fn lost_observation_retries_on_the_injected_clock_and_leaving_cancels_it() {
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let target = transport.lock().focused.clone().unwrap();
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut following = std::pin::pin!(transport.follow_sessions(updates));
    let lost = || -> agstui_driving_core::ObservationStream {
        stream::iter([Ok(Event::Ended(EndReason::Lost))]).boxed()
    };
    *backend.observation.lock().unwrap() = Some(lost());
    assert!(futures_util::poll!(&mut following).is_pending());
    assert!(transport.lost_at_ms().is_some());
    for backoff in [1, 2, 4, 8, 16, 30, 30] {
        *backend.observation.lock().unwrap() = Some(lost());
        clock.advance(Duration::from_millis(backoff * 1000 - 1));
        assert!(futures_util::poll!(&mut following).is_pending());
        assert!(backend.observation.lock().unwrap().is_some());
        clock.advance(Duration::from_millis(1));
        assert!(futures_util::poll!(&mut following).is_pending());
        assert!(backend.observation.lock().unwrap().is_none());
    }
    *backend.observation.lock().unwrap() = Some(
        stream::iter([Ok(Event::SnapshotEnd(Cursor {
            epoch: 9,
            sequence: 2,
        }))])
        .chain(stream::pending())
        .boxed(),
    );
    assert!(transport.retry_lost(&target));
    assert!(futures_util::poll!(&mut following).is_pending());
    assert_eq!(transport.lost_at_ms(), None);
    transport.detach();
    *backend.observation.lock().unwrap() = Some(lost());
    clock.advance(Duration::from_secs(60));
    assert!(futures_util::poll!(&mut following).is_pending());
    assert!(backend.observation.lock().unwrap().is_some());
}
