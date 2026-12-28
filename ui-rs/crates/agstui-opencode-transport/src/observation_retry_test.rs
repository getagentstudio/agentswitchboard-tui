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

#[tokio::test]
async fn the_follow_precedes_the_first_list_and_collapses_hints_during_a_read() {
    use crate::{opencode_transport::tests::setup_with_backend, route_backend::Backend};
    use agentstudio_gateway_contract::observation_records::OrderedRecord;
    use std::sync::atomic::Ordering;
    let (transport, backend) = setup_with_backend(Backend {
        first_approval_release: Some(Default::default()),
        ..Default::default()
    });
    open(&transport).await;
    let (feed, rx) = tokio::sync::mpsc::unbounded_channel();
    *backend.observation.lock().unwrap() = Some(
        stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (Ok(item), rx))
        })
        .boxed(),
    );
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut following = std::pin::pin!(transport.follow_sessions(updates));
    let mut reads = || {
        assert!(futures_util::FutureExt::now_or_never(following.as_mut()).is_none());
        backend.approval_calls.load(Ordering::SeqCst)
    };
    assert_eq!(reads(), 0);
    assert!(backend.observation.lock().unwrap().is_none());
    feed.send(Event::SnapshotEnd(Cursor {
        epoch: 9,
        sequence: 0,
    }))
    .unwrap();
    assert_eq!(reads(), 1);
    for sequence in 1..=4 {
        feed.send(Event::Live {
            cursor: Cursor { epoch: 9, sequence },
            record: OrderedRecord {
                sequence,
                event: TranscriptEvent::ApprovalsChanged,
            },
        })
        .unwrap();
        assert_eq!(reads(), 1);
    }
    backend
        .first_approval_release
        .as_ref()
        .unwrap()
        .notify_one();
    assert_eq!(reads(), 2);
    assert_eq!(reads(), 2);
    feed.send(Event::Live {
        cursor: Cursor {
            epoch: 9,
            sequence: 5,
        },
        record: OrderedRecord {
            sequence: 5,
            event: TranscriptEvent::TurnBaseline {
                open_turn_id: Some("other".into()),
            },
        },
    })
    .unwrap();
    assert_eq!(reads(), 3);
    assert_eq!(
        transport.with_projection(|p| p.running_turn_id().map(str::to_owned)),
        Some(Some("other".into()))
    );
    feed.send(Event::Live {
        cursor: Cursor {
            epoch: 9,
            sequence: 6,
        },
        record: OrderedRecord {
            sequence: 6,
            event: TranscriptEvent::TurnBaseline { open_turn_id: None },
        },
    })
    .unwrap();
    assert_eq!(reads(), 4);
    assert_eq!(
        transport.with_projection(|p| p.running_turn_id().is_none()),
        Some(true)
    );
    feed.send(Event::Ended(EndReason::Lost)).unwrap();
    assert_eq!(reads(), 4);
    let target = transport.lock().focused.clone().unwrap();
    *backend.observation.lock().unwrap() = Some(
        stream::iter([
            Ok(Event::History {
                cursor: Cursor {
                    epoch: 10,
                    sequence: 1,
                },
                record: OrderedRecord {
                    sequence: 1,
                    event: TranscriptEvent::TurnBaseline {
                        open_turn_id: Some("turn-a".into()),
                    },
                },
            }),
            Ok(Event::SnapshotEnd(Cursor {
                epoch: 10,
                sequence: 1,
            })),
        ])
        .chain(stream::pending())
        .boxed(),
    );
    assert!(transport.retry_lost(&target));
    assert_eq!(reads(), 5);
    assert_eq!(
        transport.with_projection(|p| p.running_turn_id().map(str::to_owned)),
        Some(Some("turn-a".into()))
    );
    transport.interrupt_turn(&target, "turn-stale").await;
    assert!(backend.commands.lock().unwrap().is_empty());
    transport.interrupt_turn(&target, "turn-a").await;
    assert_eq!(backend.commands.lock().unwrap().len(), 1);
    transport.detach();
    assert_eq!(reads(), 5);
}
