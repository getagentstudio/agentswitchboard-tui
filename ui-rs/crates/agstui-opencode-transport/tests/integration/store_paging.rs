use crate::relay_fixture::{Fixture, target};
use adapter_api::generated::{SessionID, SessionMessageInfo};
use agentstudio_test_support::ManualLinkClock;
use agstui_opencode_transport::{ProjectionStoreBridge, SwitchboardTransport};
use agstui_projection::ProjectionLimits;
use serde_json::{Value, json};
use std::sync::{Arc, atomic::Ordering};

fn transcript_message(number: usize, position: usize) -> Value {
    let order = position.to_string();
    let text = json!({"text":format!("row {number}"),"cut":false});
    let body = if number.is_multiple_of(2) {
        json!({
            "kind":"assistant", "group":{"id":format!("g{number}"),"order":order},
            "body":{"kind":"message","text":text}
        })
    } else {
        json!({"kind":"user","body":{"kind":"message","sender":"reader","text":text}})
    };
    json!({"items":[{
        "id":format!("m{number}"),"order":order,"firstSeenAtMs":10,"body":body
    }]})
}

#[tokio::test]
async fn mixed_transcript_pages_back_to_the_start_and_returns_to_the_live_tail_at_520() {
    tokio::task::LocalSet::new()
        .run_until(async {
            // Preserve the relay's 100-position pin boundaries, placing 60 messages
            // in each range (40 in the oldest) for a 520-message transcript.
            let fixture = Fixture::with_reply_edit(|reply| {
                let Some(page) = reply.get_mut("page") else {
                    return;
                };
                let boundary = page["older"]["from"]
                    .as_str()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                let last = 520 - (4901 - boundary) / 100 * 60;
                let first = last.saturating_sub(59).max(1);
                if first == 1 {
                    page["older"] = json!({"kind":"exhausted"});
                }
                if last < 520 {
                    page["newer"]["from"] = json!((boundary + last - first).to_string());
                }
                page["messages"] = (first..=last)
                    .map(|n| transcript_message(n, boundary + n - first))
                    .collect();
            })
            .await;
            let transport = Arc::new(
                SwitchboardTransport::new(
                    fixture.backend.clone(),
                    Arc::new(ManualLinkClock::new()),
                    Arc::new(|| panic!("unexpected command")),
                    ProjectionLimits::default(),
                )
                .unwrap(),
            );
            let mut bridge = ProjectionStoreBridge::local(transport.clone()).unwrap();
            bridge
                .data()
                .client()
                .session_list(&Default::default())
                .await
                .unwrap();
            let id = SessionID::from("ses_one");
            bridge.open(id.clone()).await.unwrap();
            for _ in 0..8 {
                bridge.older(0..20).await.unwrap();
            }
            assert_eq!(transport.with_projection(|p| p.newer_trimmed()), Some(true));
            let loaded = bridge.data().read(|state| {
                assert!(state.has_newer_messages(&id));
                let rows = state.messages(&id);
                // Turn markers share the store's row budget with the messages.
                assert!(rows.len() <= opencode_store::MAX_MESSAGES);
                let numbers = turn_numbers(rows);
                assert_eq!(numbers.first(), Some(&1));
                assert!(*numbers.last().unwrap() < 520);
                // An unsettled row in the prefix would trigger a per-message
                // refresh even if the declared 404 let the head read finish.
                for row in rows {
                    if let SessionMessageInfo::Assistant(answer) = row {
                        assert_eq!(answer.time.completed, Some(10.0));
                    }
                }
                numbers
            });
            let message_id = |n: usize| {
                if n.is_multiple_of(2) {
                    format!("saved:book:group:g{n}")
                } else {
                    format!("saved:book:item:m{n}")
                }
            };
            let newest = *loaded.last().unwrap();
            let keep = opencode_store::Keep {
                oldest: message_id(newest - 19),
                newest: message_id(newest),
            };
            assert!(
                bridge
                    .data()
                    .message_window(&id, opencode_store::Window::Newer, Some(keep))
                    .await
                    .unwrap()
            );
            bridge.data().message_sync(&id).await.unwrap();
            // Markers leave room for fewer messages, so the return starts one page lower.
            assert_eq!(fixture.pages.load(Ordering::SeqCst), 13);
            assert_eq!(
                transport.with_projection(|p| p.newer_trimmed()),
                Some(false)
            );
            bridge.data().read(|state| {
                assert!(!state.has_newer_messages(&id));
                let rows = state.messages(&id);
                // At the settled live tail the newest answer also ends its turn.
                assert_eq!(rows.last().unwrap().id(), "saved:book:group:g520:idle");
                let numbers = turn_numbers(rows);
                assert_eq!(numbers.last(), Some(&520));
                assert!(rows.len() <= opencode_store::MAX_MESSAGES);
                assert!(numbers.len() > 20);
            });
            drop(bridge);
            drop(transport);
            fixture.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn relay_rejects_replaced_pins_and_skipped_positions() {
    use agentstudio_gateway_contract::session_read_wire::{
        DecimalPosition, PageSelector, ReadPageArguments, ReadPageReply, StartAgainReason,
    };
    use agstui_driving_core::GatewayBackendPort;
    let fixture = Fixture::start().await;
    let read = |selector| {
        fixture.backend.read_page(ReadPageArguments {
            target: target("ses_one"),
            selector,
            message_limit: 100,
            max_bytes: 409600,
        })
    };
    for expected in ["pin-1", "pin-2"] {
        let ReadPageReply::Ok { page, .. } = read(PageSelector::Newest).await.unwrap() else {
            panic!("missing newest page")
        };
        assert_eq!(page.pin_id, expected);
    }
    for (pin_id, before) in [("pin-1", 4901), ("pin-2", 4801)] {
        let reply = read(PageSelector::OlderThan {
            pin_id: pin_id.into(),
            before: DecimalPosition(before),
        })
        .await
        .unwrap();
        assert_eq!(
            reply,
            ReadPageReply::StartAgain {
                target: target("ses_one"),
                reason: StartAgainReason::PinExpired
            }
        );
    }
    fixture.shutdown().await;
}

fn assert_window(bridge: &ProjectionStoreBridge, id: &SessionID, first: usize, last: usize) {
    bridge.data().read(|state| {
        let rows = state.messages(id);
        assert_eq!(rows.len(), last - first + 1);
        for (offset, row) in rows.iter().enumerate() {
            assert_eq!(row.id(), format!("saved:book:item:m{}", first + offset));
        }
    });
}

#[tokio::test]
async fn newer_window_after_trim_returns_to_tail_and_can_page_older_again() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let fixture = Fixture::start().await;
            let transport = Arc::new(
                SwitchboardTransport::new(
                    fixture.backend.clone(),
                    Arc::new(ManualLinkClock::new()),
                    Arc::new(|| panic!("unexpected command")),
                    ProjectionLimits::new(400, 4 * 1024 * 1024, 100, 400 * 1024, 600, 256 * 1024)
                        .unwrap(),
                )
                .unwrap(),
            );
            let mut bridge = ProjectionStoreBridge::local(transport.clone()).unwrap();
            bridge
                .data()
                .client()
                .session_list(&Default::default())
                .await
                .unwrap();
            let id = SessionID::from("ses_one");
            bridge.open(id.clone()).await.unwrap();
            for _ in 0..6 {
                bridge.older(0..20).await.unwrap();
            }
            assert_window(&bridge, &id, 4301, 4700);
            assert!(bridge.data().state().has_newer_messages(&id));
            assert_eq!(transport.with_projection(|p| p.newer_trimmed()), Some(true));
            let keep = opencode_store::Keep {
                oldest: "saved:book:item:m4681".into(),
                newest: "saved:book:item:m4700".into(),
            };
            assert!(
                bridge
                    .data()
                    .message_window(&id, opencode_store::Window::Newer, Some(keep))
                    .await
                    .unwrap()
            );
            // Join the head read scheduled by follow_tail.
            bridge.data().message_sync(&id).await.unwrap();
            assert_eq!(
                transport.with_projection(|p| p.newer_trimmed()),
                Some(false)
            );
            assert!(!bridge.data().state().has_newer_messages(&id));
            assert_window(&bridge, &id, 4301, 5000);
            assert_eq!(
                bridge.data().state().older_messages(&id),
                Some(("1-1-7", false))
            );
            let reads = fixture.pages.load(Ordering::SeqCst);
            assert_eq!(reads, 11);
            bridge.older(0..20).await.unwrap();
            assert_eq!(fixture.pages.load(Ordering::SeqCst), reads + 4);
            assert_window(&bridge, &id, 4201, 4600);
            bridge.older(0..20).await.unwrap();
            assert_eq!(fixture.pages.load(Ordering::SeqCst), reads + 5);
            assert_window(&bridge, &id, 4101, 4500);
            assert!(bridge.data().state().has_newer_messages(&id));
            let keep = opencode_store::Keep {
                oldest: "saved:book:item:m4481".into(),
                newest: "saved:book:item:m4500".into(),
            };
            assert!(
                bridge
                    .data()
                    .message_window(&id, opencode_store::Window::Newer, Some(keep))
                    .await
                    .unwrap()
            );
            bridge.data().message_sync(&id).await.unwrap();
            assert!(!bridge.data().state().has_newer_messages(&id));
            assert_window(&bridge, &id, 4601, 5000);
            drop(bridge);
            drop(transport);
            fixture.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn fifty_pages_are_contiguous_bounded_and_evicted_on_switch() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let fixture = Fixture::start().await;
            let limits =
                ProjectionLimits::new(400, 4 * 1024 * 1024, 100, 400 * 1024, 600, 256 * 1024)
                    .unwrap();
            let transport = Arc::new(
                SwitchboardTransport::new(
                    fixture.backend.clone(),
                    Arc::new(ManualLinkClock::new()),
                    Arc::new(|| panic!("unexpected command")),
                    limits,
                )
                .unwrap(),
            );
            let mut bridge = ProjectionStoreBridge::local(transport.clone()).unwrap();
            let listed = bridge
                .data()
                .client()
                .session_list(&Default::default())
                .await
                .unwrap();
            assert_eq!(listed.data.len(), 2);
            let id = SessionID::from("ses_one");
            bridge.open(id.clone()).await.unwrap();
            for page in 1..=50 {
                if page > 1 {
                    bridge.older(0..20).await.unwrap()
                }
                assert_eq!(fixture.pages.load(Ordering::SeqCst), page);
                let first = 5001 - page * 100;
                let count = (page * 100).min(400);
                bridge.data().read(|state| {
                    let rows = state.messages(&id);
                    assert_eq!(rows.len(), count, "store page {page}");
                    for (offset, row) in rows.iter().enumerate() {
                        assert_eq!(row.id(), format!("saved:book:item:m{}", first + offset));
                    }
                });
                assert_eq!(
                    transport.with_projection(|p| p.messages().len()),
                    Some(count)
                );
            }
            use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, SearchHitRef};
            use agstui_opencode_transport::SearchJump;
            let hit = SearchHitRef {
                history_id: "book".into(),
                item_id: "m2500".into(),
                place: DecimalPosition(2500),
                revision: DecimalPosition(1),
            };
            bridge.jump(SearchJump::Around(hit.clone())).await.unwrap();
            assert_eq!(
                bridge.data().state().messages(&id)[49].id(),
                "saved:book:item:m2500"
            );
            assert_eq!(fixture.pages.load(Ordering::SeqCst), 51);
            bridge
                .jump(SearchJump::NewestThroughHit(hit))
                .await
                .unwrap();
            assert_eq!(
                bridge.data().state().messages(&id)[0].id(),
                "saved:book:item:m2500"
            );
            assert_eq!(fixture.pages.load(Ordering::SeqCst), 52);
            let other = SessionID::from("ses_two");
            bridge.open(other.clone()).await.unwrap();
            assert_eq!(bridge.data().state().messages(&id).len(), 0);
            assert_eq!(bridge.data().state().messages(&other).len(), 100);
            bridge.detach();
            assert_eq!(bridge.data().state().messages(&other).len(), 0);
            assert!(transport.with_projection(|_| ()).is_none());
            drop(bridge);
            drop(transport);
            fixture.shutdown().await;
        })
        .await;
}

/// Message numbers in `rows`, checking the turn shape OpenCode times turns by: messages
/// are contiguous, every answer a prompt follows is closed by exactly its own idle marker,
/// and a marker only follows its answer (or leads a window whose answer was trimmed).
fn turn_numbers(rows: &[SessionMessageInfo]) -> Vec<usize> {
    let mut numbers = Vec::new();
    let mut previous: Option<&str> = None;
    for (index, row) in rows.iter().enumerate() {
        let id = row.id();
        if let Some(answer) = id.strip_suffix(":idle") {
            assert!(matches!(row, SessionMessageInfo::Idle(_)), "{id}");
            assert!(index == 0 || previous == Some(answer), "stray marker {id}");
        } else {
            let unclosed = previous.is_some_and(|p| p.contains(":group:") && !p.ends_with(":idle"));
            assert!(
                !(id.contains(":item:") && unclosed),
                "{id} follows an open turn"
            );
            let number = id.rsplit(':').next().and_then(|tail| tail.get(1..));
            let number = number.and_then(|digits| digits.parse::<usize>().ok());
            assert!(number.is_some(), "unnumbered row {id}");
            numbers.extend(number);
        }
        previous = Some(id);
    }
    assert!(
        numbers
            .windows(2)
            .all(|pair| matches!(pair, [older, newer] if *newer == older + 1)),
        "{numbers:?}"
    );
    numbers
}
