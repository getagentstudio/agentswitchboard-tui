use crate::clock_tracker::TrackedClock;
use crate::fixture::fixture_script::ReadTiming;
use crate::session::router_item_view::RouterItemView;
use crate::session::session_source::{SourcePage, SourcePageSelector};
use agentstudio_gateway_contract::session_read_wire::PageEdge;

use futures_util::{FutureExt, StreamExt};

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
            Some(SessionObservation::History {
                record: OrderedRecord {
                    event: TranscriptEvent::TurnBaseline { open_turn_id: None },
                    ..
                },
                ..
            })
        ));
        assert!(matches!(
            subscription.next().await,
            Some(SessionObservation::SnapshotEnd(Cursor {
                sequence: 9_007_199_254_740_993,
                ..
            }))
        ));
        assert!(matches!(
            subscription.next().await,
            Some(SessionObservation::Live {
                cursor: Cursor {
                    sequence: 9_007_199_254_740_994,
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
                sequence: 9_007_199_254_740_995,
                ..
            },
            ..
        })
    ));
}

fn page_request(selector: SourcePageSelector, item_limit: u32) -> SourcePageRequest {
    SourcePageRequest {
        target: fixture_target(),
        selector,
        item_limit,
        max_bytes: 4 * 1024 * 1024,
    }
}

async fn read(source: &Arc<FixtureSessionSource>, request: SourcePageRequest) -> SourcePage {
    match source
        .read_page(request, CancellationToken::new())
        .await
        .unwrap()
    {
        SourcePageOutcome::Page(page) => page,
        other => panic!("expected a page, got {other:?}"),
    }
}

#[tokio::test]
async fn observation_replays_only_the_newest_page_but_all_520_records_remain_readable() {
    let records = (1..=520)
        .map(|sequence| {
            record(
                sequence,
                &format!("item_{sequence}"),
                TranscriptItemKind::UserMessage,
                "saved message",
            )
        })
        .collect();
    let source = Arc::new(
        FixtureSessionSource::from_records(1, records)
            .with_timing(ReadTiming::default(), Arc::new(TrackedClock::default())),
    );

    for (after_sequence, first) in [(None, 457), (Some(500), 501), (Some(520), 521)] {
        let request = ObserveArguments {
            target: fixture_target(),
            timeout_seconds: 5,
            max_events: 4096,
            max_bytes: 1_048_576,
            after_sequence,
            epoch: after_sequence.map(|_| 1),
        };
        let mut stream = source
            .observe(request, CancellationToken::new())
            .await
            .unwrap();
        for expected in first..=520 {
            let Some(Some(SessionObservation::History { cursor, record })) =
                stream.next().now_or_never()
            else {
                panic!("missing history record {expected}");
            };
            assert_eq!(
                (cursor.epoch, cursor.sequence, record.sequence),
                (1, expected, expected)
            );
        }
        assert!(matches!(
            stream.next().await,
            Some(SessionObservation::History {
                record: OrderedRecord {
                    event: TranscriptEvent::TurnBaseline { open_turn_id: None },
                    sequence: 521
                },
                ..
            })
        ));
        assert!(matches!(
            stream.next().now_or_never(),
            Some(Some(SessionObservation::SnapshotEnd(Cursor {
                epoch: 1,
                sequence: 521,
            })))
        ));
    }

    let mut selector = SourcePageSelector::Newest;
    let mut orders = Vec::new();
    loop {
        let page = read(&source, page_request(selector, 64)).await;
        assert!(!page.items.is_empty() && page.items.len() <= 64);
        assert_eq!(page.as_of.event().0, 520);
        for item in page.items.iter().rev() {
            orders.push(RouterItemView::read(item).unwrap().order);
        }
        assert!(orders.len() <= 520, "older page repeated");
        let PageEdge::More { from } = page.older else {
            break;
        };
        selector = SourcePageSelector::OlderThan {
            pin_id: page.pin_id,
            before: from,
        };
    }
    assert_eq!(orders, (1..=520).rev().collect::<Vec<_>>());
}

#[tokio::test]
async fn recorded_turns_source_pins_newest_page_keeps_raw_payloads_and_pages_older() {
    let source = Arc::new(FixtureSessionSource::recorded_turns().unwrap());
    let first_page = read(&source, page_request(SourcePageSelector::Newest, 4)).await;
    assert_eq!(first_page.items.len(), 4);
    let PageEdge::More { from } = first_page.older.clone() else {
        panic!("recorded turns hold more than four items");
    };
    assert_eq!(first_page.as_of.event().0, 9_007_199_254_741_075);
    // Nested tool input numbers stay byte-for-byte in the raw Router item.
    let raw_item = first_page
        .items
        .iter()
        .map(RawRouterItem::as_str)
        .find(|item| item.contains("custom_probe"))
        .unwrap();
    assert!(raw_item.contains("\"sequence\":9007199254740991"));

    // Walk older pages under the same pin until the history is exhausted.
    let mut before = Some(from);
    let mut total = first_page.items.len();
    while let Some(place) = before {
        let page = read(
            &source,
            page_request(
                SourcePageSelector::OlderThan {
                    pin_id: first_page.pin_id.clone(),
                    before: place,
                },
                5,
            ),
        )
        .await;
        assert_eq!(page.pin_id, first_page.pin_id);
        assert!(!page.items.is_empty());
        total += page.items.len();
        before = match page.older {
            PageEdge::More { from } => Some(from),
            PageEdge::Exhausted => None,
        };
    }
    assert_eq!(total, 14);
}

#[tokio::test]
async fn pinned_page_reads_bodies_as_of_its_pin_not_later_revisions() {
    let source = Arc::new(FixtureSessionSource::recorded_turns().unwrap());
    let pinned = read(&source, page_request(SourcePageSelector::Newest, 64)).await;
    let edited = r#"{"id":"item_claude_user_1","turn":"turn_claude_1","order":"1","firstSeenAtMs":1700000001000,"body":{"kind":"user","body":{"kind":"message","sender":"","text":{"cut":false,"text":"edited after the pin"}}}}"#;
    source
        .append_session_item(1, RawValue::from_string(edited.into()).unwrap())
        .unwrap();
    let late = read(
        &source,
        page_request(
            SourcePageSelector::OlderThan {
                pin_id: pinned.pin_id.clone(),
                before: DecimalPosition(2),
            },
            5,
        ),
    )
    .await;
    assert_eq!(late.items.len(), 1);
    assert!(!late.items[0].as_str().contains("edited after the pin"));
    let fresh = read(&source, page_request(SourcePageSelector::Newest, 64)).await;
    assert_eq!(
        fresh.items.len(),
        14,
        "an update is a revision, not a new item"
    );
    assert!(fresh.items[0].as_str().contains("edited after the pin"));
}

/// A source whose page reads are held 10 s on a clock only the test advances.
fn held_source(clock: &TrackedClock) -> Arc<FixtureSessionSource> {
    Arc::new(FixtureSessionSource::recorded_turns().unwrap().with_timing(
        ReadTiming {
            page_read_delay_ms: 10_000,
            ..ReadTiming::default()
        },
        Arc::new(clock.clone()),
    ))
}

fn spawn_newest_read(
    source: &Arc<FixtureSessionSource>,
    cancellation: CancellationToken,
) -> tokio::task::JoinHandle<Result<SourcePageOutcome, SourceReadError>> {
    let source = source.clone();
    tokio::spawn(async move {
        source
            .read_page(page_request(SourcePageSelector::Newest, 4), cancellation)
            .await
    })
}

#[tokio::test]
async fn held_read_ends_cancelled_and_is_counted_when_its_reader_cancels() {
    let clock = TrackedClock::default();
    let source = held_source(&clock);
    let cancellation = CancellationToken::new();
    let reading = spawn_newest_read(&source, cancellation.clone());
    clock.until_sleeping(1).await;

    cancellation.cancel();

    let ended = reading.await.unwrap();
    assert!(matches!(ended, Err(SourceReadError::Cancelled)));
    assert_eq!(source.read_counts(), (1, 1));
}

#[tokio::test]
async fn held_read_answers_only_once_its_clock_passes_the_delay() {
    let clock = TrackedClock::default();
    let source = held_source(&clock);
    let reading = spawn_newest_read(&source, CancellationToken::new());
    clock.until_sleeping(1).await;

    clock.advance(Duration::from_millis(9_999));
    // Let the woken read run and look at the clock again (single-threaded: it runs now).
    for _ in 0..3 {
        tokio::task::yield_now().await;
    }
    assert!(!reading.is_finished(), "answered before its delay passed");
    clock.advance(Duration::from_millis(1));

    let answered = reading.await.unwrap();
    assert!(matches!(answered, Ok(SourcePageOutcome::Page(_))));
    assert_eq!(source.read_counts(), (1, 0));
}

#[tokio::test]
async fn search_reports_hit_depth_below_the_newest_message() {
    let source = Arc::new(FixtureSessionSource::recorded_turns().unwrap());
    let result = source
        .search(
            SourceSearchRequest {
                endpoint: fixture_target().endpoint,
                words: "gateway tests".to_owned().try_into().unwrap(),
                limit: 10,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let user_hit = result
        .hits
        .iter()
        .find(|hit| hit.hit.item_id == "item_claude_user_1")
        .unwrap();
    // Newest first: antigravity group, antigravity user, cursor group, cursor user, claude group, claude user.
    assert_eq!(user_hit.depth_at_cut, Some(6));
    assert_eq!(
        user_hit.matched_field,
        agentstudio_gateway_contract::session_read_wire::SearchMatchedField::UserMessage
    );
}

#[tokio::test]
async fn inspect_reports_the_running_session_at_its_saved_head() {
    // Arrange
    let source = Arc::new(FixtureSessionSource::default());
    source
        .append_notice("Saved after attachment".into())
        .unwrap();

    // Act
    let inspected = source
        .inspect(InspectArguments {
            target: fixture_target(),
        })
        .await
        .unwrap();

    // Assert: the head is the newest saved event, not the one the source started with.
    assert_eq!(inspected.target, fixture_target());
    assert_eq!(
        inspected.readiness,
        SessionReadiness::Live {
            history_id: "history-1".to_owned(),
            saved_head: DecimalPosition(9_007_199_254_740_993),
            router_run_id: "run-1".to_owned(),
        }
    );
}

#[tokio::test]
async fn live_claude_recording_updates_each_pending_call_in_place() {
    let source = Arc::new(
        FixtureSessionSource::from_recorded_turns_json(
            include_str!("../../../../scripts/verification/tui/live-claude.json"),
            Arc::new(TrackedClock::default()),
        )
        .unwrap(),
    );
    for expected in [
        &["pending"][..],
        &["completed", "pending"],
        &["completed", "completed", "pending"],
        &["completed", "completed", "failed", "pending"],
        &["completed", "completed", "failed", "failed"],
    ] {
        if expected.len() > 1 {
            assert!(source.publish_next_scripted_batch().unwrap());
        }
        let page = read(&source, page_request(SourcePageSelector::Newest, 64)).await;
        let states = page
            .items
            .iter()
            .filter_map(|raw| {
                let item: serde_json::Value = serde_json::from_str(raw.as_str()).unwrap();
                let call = item.pointer("/body/body/call")?;
                assert_eq!(call["sourceName"]["text"], "Bash");
                Some(call["state"]["kind"].as_str().unwrap().to_owned())
            })
            .collect::<Vec<_>>();
        assert_eq!(states, expected);
    }
    assert!(!source.publish_next_scripted_batch().unwrap());
    let page = read(&source, page_request(SourcePageSelector::Newest, 64)).await;
    let output = page
        .items
        .iter()
        .filter_map(|raw| {
            let item: serde_json::Value = serde_json::from_str(raw.as_str()).unwrap();
            Some(
                item.pointer("/body/body/call/state/output/text")?
                    .as_str()?
                    .to_owned(),
            )
        })
        .collect::<String>();
    assert_eq!(output.matches("User refused permission").count(), 2);
    assert_eq!(output.matches("STEP7-ALLOW-OK").count(), 2);
}

#[tokio::test]
async fn an_outside_turn_and_a_wait_decided_elsewhere_publish_both_edges() {
    use crate::approvals::session_approval_source::{ApprovalDecision, SessionApprovalSource};
    use agentstudio_gateway_contract::{
        local_approval_wire::{ApprovalDecideReply, GatewayApprovalAnswer},
        observation_records::TurnActivity,
    };
    use serde_json::json;
    let id = "01938a3e-7c2d-7a11-8b22-3344556678b1";
    let script = json!({"turns":[],"liveScript":[
        [{"kind":"turnChanged","turnId":"outside","state":"running"}],
        [{"kind":"raiseApproval","request":{
            "kind":"providerApproval","requestId":id,"sessionId":"01938a3e-7c2d-7a11-8b22-3344556677c2",
            "offer":{"title":"Read","description":null,"subject":"docs/guide.md","options":[
                {"id":1,"label":"Allow once","effect":"allow","lasts":{"kind":"thisRequest"}},
                {"id":2,"label":"Reject","effect":"decline","lasts":{"kind":"thisRequest"}}]},
            "state":{"kind":"waiting","status":"pending"},
            "window":{"raisedAt":"2026-12-11T10:00:00Z","deadline":"2026-12-11T11:00:00Z"}
        }}],
        [{"kind":"turnChanged","turnId":"outside","state":"ended"}]
    ]});
    let source = Arc::new(
        FixtureSessionSource::from_recorded_turns_json(
            &script.to_string(),
            Arc::new(TrackedClock::default()),
        )
        .unwrap(),
    );
    source.enable_daily_driving();
    let signals = source.clone();
    let approvals = source
        .scripted_approvals()
        .with_changes(Arc::new(move |target| {
            signals.approvals_changed(target).unwrap()
        }));
    let target = fixture_target();
    assert!(
        approvals
            .list_waiting_approvals(&target)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(source.publish_next_scripted_batch().unwrap());
    assert!(source.publish_next_scripted_batch().unwrap());
    assert_eq!(
        approvals.list_waiting_approvals(&target).await.unwrap()[0].request_id(),
        id
    );
    for _ in 0..2 {
        let decision = ApprovalDecision {
            request_id: id.into(),
            operation_id: "01938a3e-7c2d-7d11-8b22-3344556679a1".into(),
            answer: GatewayApprovalAnswer::Approval { option_id: 1 },
        };
        assert_eq!(
            approvals.decide_approval(&target, decision).await.unwrap(),
            ApprovalDecideReply::SavedDecision {}
        );
    }
    assert!(
        approvals
            .list_waiting_approvals(&target)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(source.publish_next_scripted_batch().unwrap());
    let events = source
        .snapshot()
        .unwrap()
        .1
        .into_iter()
        .map(|r| r.event)
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            TranscriptEvent::TurnActivity {
                turn_id: "outside".into(),
                activity: TurnActivity::Running
            },
            TranscriptEvent::ApprovalsChanged,
            TranscriptEvent::ApprovalsChanged,
            TranscriptEvent::TurnActivity {
                turn_id: "outside".into(),
                activity: TurnActivity::Ended
            },
        ]
    );
}

#[path = "observation_cut_test.rs"]
mod cut_tests;
