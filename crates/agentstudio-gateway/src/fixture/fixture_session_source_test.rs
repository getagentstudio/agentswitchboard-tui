#![allow(clippy::unwrap_used)]

use futures_util::StreamExt;

use super::*;

#[tokio::test]
async fn one_cut_buffers_live_independently_for_two_subscriptions() {
    let source = Arc::new(FixtureSessionSource::default());
    let cancellation = CancellationToken::new();
    let request = ObserveArguments {
        target: fixture_target(),
        timeout_seconds: 5,
        max_events: 20,
        max_bytes: 2048,
        after_sequence: None,
        epoch: None,
    };
    let mut first = source
        .observe(request.clone(), cancellation.clone())
        .await
        .unwrap();
    let mut second = source
        .observe(request, CancellationToken::new())
        .await
        .unwrap();

    source
        .append_notice("Arrived after subscription, before history was read".into())
        .unwrap();

    for subscription in [&mut first, &mut second] {
        assert!(matches!(
            subscription.next().await,
            Some(SessionObservation::History {
                cursor: Cursor {
                    sequence: 9_007_199_254_740_991,
                    ..
                },
                ..
            })
        ));
        assert!(matches!(
            subscription.next().await,
            Some(SessionObservation::History {
                cursor: Cursor {
                    sequence: 9_007_199_254_740_992,
                    ..
                },
                ..
            })
        ));
        assert!(matches!(
            subscription.next().await,
            Some(SessionObservation::SnapshotEnd(Cursor {
                sequence: 9_007_199_254_740_992,
                ..
            }))
        ));
        assert!(matches!(
            subscription.next().await,
            Some(SessionObservation::Live {
                cursor: Cursor {
                    sequence: 9_007_199_254_740_993,
                    ..
                },
                ..
            })
        ));
    }

    cancellation.cancel();
    assert!(matches!(
        first.next().await,
        Some(SessionObservation::Ended(EndReason::Cancelled))
    ));
    assert!(first.next().await.is_none());
    source
        .append_notice("Visible only to the remaining subscription".into())
        .unwrap();
    assert!(matches!(
        second.next().await,
        Some(SessionObservation::Live {
            cursor: Cursor {
                sequence: 9_007_199_254_740_994,
                ..
            },
            ..
        })
    ));
}

#[tokio::test]
async fn recorded_turns_source_preserves_sparse_positions_raw_payloads_and_pages() {
    let source = Arc::new(FixtureSessionSource::recorded_turns().unwrap());
    let first_page = source
        .read_page(ReadPageArguments {
            target: fixture_target(),
            before_sequence: None,
            limit: 4,
        })
        .await
        .unwrap();
    assert_eq!(first_page.items.len(), 4);
    assert!(first_page.has_more);
    assert_eq!(
        first_page.oldest_sequence,
        Some(first_page.items[0].sequence)
    );
    assert_eq!(
        first_page.newest_sequence,
        Some(first_page.items.last().unwrap().sequence)
    );
    // Verify nested tool input numbers remain untouched byte-for-byte in RawRouterItem.
    let raw_item = first_page
        .items
        .iter()
        .find_map(|record| match &record.event {
            TranscriptEvent::SessionItem { item } if item.as_str().contains("custom_probe") => {
                Some(item.as_str())
            }
            _ => None,
        })
        .unwrap();
    assert!(
        raw_item.contains("\"sequence\": 9007199254740991")
            || raw_item.contains("\"sequence\":9007199254740991")
    );

    // Walk older pages until end-of-history.
    let mut cursor = first_page.oldest_sequence;
    let mut total = first_page.items.len();
    while let Some(before) = cursor {
        let page = source
            .read_page(ReadPageArguments {
                target: fixture_target(),
                before_sequence: Some(before),
                limit: 5,
            })
            .await
            .unwrap();
        assert!(!page.items.is_empty());
        assert!(page.items.iter().all(|record| record.sequence < before));
        total += page.items.len();
        cursor = if page.has_more {
            page.oldest_sequence
        } else {
            None
        };
    }
    assert_eq!(total, 14);
}
