//! History through the same follow task as the desktop, with a controllable peer.
use super::*;
use crate::opencode_transport::tests::{open, setup};
use agentstudio_gateway_contract::{
    local_approval_wire::{NO_APPROVAL_SOURCE, SessionApprovalsReply},
    observation_records::OrderedRecord,
};
use agentstudio_test_support::{ManualLinkClock, ReachTracker, campaign_settings};
use agstui_driving_core::{ChatConnection, ObservationStream};
use futures_util::poll;
use hegel::{Hegel, generators as draw};
use std::sync::{Arc, atomic::Ordering::SeqCst};
use tokio::sync::{Notify, mpsc};

#[path = "follow_clock_test.rs"]
mod follow_clock;
fn follow(running: bool) -> (mpsc::UnboundedSender<Event>, ObservationStream) {
    let (tx, rx) = mpsc::unbounded_channel();
    let cursor = Cursor {
        epoch: 7,
        sequence: 1,
    };
    tx.send(Event::History {
        cursor,
        record: OrderedRecord {
            sequence: 1,
            event: TranscriptEvent::TurnBaseline {
                open_turn_id: running.then(|| "returned".to_owned()),
            },
        },
    })
    .unwrap();
    tx.send(Event::SnapshotEnd(cursor)).unwrap();
    (
        tx,
        stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (Ok(event), rx))
        })
        .boxed(),
    )
}
fn answer(waiting: bool) -> SessionApprovalsReply {
    let items = if waiting {
        serde_json::from_value(json!([{"kind":"providerApproval","requestId":"away","title":"Waiting now","options":[{"id":1,"label":"Once","effect":"allow","lasts":"thisRequest","allowAlways":false}]}])).unwrap()
    } else {
        vec![]
    };
    SessionApprovalsReply::Ready { items }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Live,
    Lost,
    Returning,
}
fn phase(source: &SwitchboardTransport) -> Phase {
    match source.connection() {
        ChatConnection::Live => Phase::Live,
        ChatConnection::Lost { .. } => Phase::Lost,
        ChatConnection::Returning { .. } => Phase::Returning,
    }
}
const BRANCHES: [&str; 18] = [
    "loss",
    "dial failed",
    "opens",
    "page failed",
    "page arrived",
    "list failed",
    "list arrived",
    "second loss",
    "late answer",
    "reconnect live",
    "reconnect lost",
    "reconnect returning",
    "ended",
    "new approval",
    "closed",
    "archived",
    "healthy",
    "unsupported",
];

async fn history(actions: &[usize], unsupported: bool, mut mark: impl FnMut(usize)) {
    let (mut source, b) = setup();
    let clock = Arc::new(follow_clock::FollowClock::default());
    source.clock = clock.clone();
    open(&source).await;
    let target = source.lock().focused.clone().unwrap();
    let mut updates = source.attached.subscribe();
    updates.mark_changed();
    let (mut link, initial) = follow(true);
    *b.observation.lock().unwrap() = Some(initial);
    b.approval_replies
        .lock()
        .unwrap()
        .push_back(Some(answer(false)));
    let task = source.follow_sessions(updates);
    tokio::pin!(task);
    macro_rules! expect_phase {
        ($phase:expr) => {{
            assert!(poll!(&mut task).is_pending());
            assert_eq!(phase(&source), $phase, "{actions:?}");
            if $phase == Phase::Lost {
                clock.assert_lost(false);
            }
        }};
    }
    expect_phase!(Phase::Live);
    let mut model = Phase::Live;
    let mut running = true;
    let mut waiting = false;
    let mut held: Option<Arc<Notify>> = None;
    let mut retired = Vec::new();
    for &action in actions {
        match action {
            0 if model != Phase::Lost => {
                link.send(Event::Ended(EndReason::Lost)).unwrap();
                if let Some(old) = held.take() {
                    retired.push(old);
                }
                mark(if model == Phase::Live { 0 } else { 7 });
                model = Phase::Lost;
            }
            1..=4 if model == Phase::Lost => {
                let (sender, stream) = follow(running);
                link = sender;
                *b.observation.lock().unwrap() = Some(stream);
                b.fail_dial.store(action == 1, SeqCst);
                b.page_unavailable.store(action == 2, SeqCst);
                if action == 3 {
                    b.approval_replies.lock().unwrap().push_back(None);
                    model = Phase::Live;
                }
                if action == 4 {
                    let gate = Arc::new(Notify::new());
                    *b.hold_next_list.lock().unwrap() = Some(gate.clone());
                    held = Some(gate);
                    model = Phase::Returning;
                }
                let pages = b.page_calls.load(SeqCst);
                let lists = b.approval_calls.load(SeqCst);
                clock.advance(Duration::from_secs(30));
                expect_phase!(model);
                assert_eq!(b.page_calls.load(SeqCst), pages + usize::from(action != 1));
                assert_eq!(
                    b.approval_calls.load(SeqCst),
                    lists + usize::from(action >= 3)
                );
                if action == 3 {
                    assert!(matches!(
                        source.lock().core.approvals(&target).unwrap().state,
                        agstui_driving_core::ApprovalListState::Unavailable { .. }
                    ));
                }
                if action >= 2 {
                    mark(2);
                }
                if action >= 3 {
                    mark(4);
                }
                match action {
                    1 => mark(1),
                    2 => mark(3),
                    3 => mark(5),
                    _ => {}
                }
                b.fail_dial.store(false, SeqCst);
                b.page_unavailable.store(false, SeqCst);
            }
            5 => {
                mark(match model {
                    Phase::Live => 9,
                    Phase::Lost => 10,
                    Phase::Returning => 11,
                });
                if let Some(old) = held.take() {
                    retired.push(old);
                }
                let (sender, stream) = follow(running);
                link = sender;
                *b.observation.lock().unwrap() = Some(stream);
                let gate = Arc::new(Notify::new());
                *b.hold_next_list.lock().unwrap() = Some(gate.clone());
                held = Some(gate);
                assert!(source.retry_lost(&target));
                model = Phase::Returning;
            }
            6 if model == Phase::Returning => {
                b.approval_replies
                    .lock()
                    .unwrap()
                    .push_back(Some(answer(waiting)));
                held.take().unwrap().notify_one();
                model = Phase::Live;
                expect_phase!(model);
                mark(6);
            }
            7 if !retired.is_empty() => {
                let revision = source.live_revision();
                for gate in retired.drain(..) {
                    gate.notify_one();
                }
                expect_phase!(model);
                assert_eq!(source.live_revision(), revision);
                mark(8);
            }
            8 if model == Phase::Lost => {
                running = false;
                waiting = false;
                mark(12);
            }
            9 if model == Phase::Lost => {
                running = true;
                waiting = true;
                mark(13);
            }
            10 | 11 if model == Phase::Returning => {
                {
                    let mut state = source.lock();
                    if action == 10 {
                        state.change_availability(
                            &target,
                            agstui_projection::AvailabilityEvent::Closed,
                        );
                    } else {
                        state.change_availability(
                            &target,
                            agstui_projection::AvailabilityEvent::Archived,
                        );
                    }
                }
                source.attached.send_replace(None);
                held.take().unwrap().notify_one();
                assert!(poll!(&mut task).is_pending());
                assert!(!source.retry_lost(&target));
                assert!(!source.connection().live());
                mark(if action == 10 { 14 } else { 15 });
                return;
            }
            _ => {}
        }
        expect_phase!(model);
    }
    // Once the server is quiet, no key or manual retry is necessary.
    if model == Phase::Live {
        link.send(Event::Ended(EndReason::Lost)).unwrap();
        expect_phase!(Phase::Lost);
        model = Phase::Lost;
    }
    b.approval_replies
        .lock()
        .unwrap()
        .push_back(Some(if unsupported {
            SessionApprovalsReply::Unavailable {
                reason: NO_APPROVAL_SOURCE.into(),
            }
        } else {
            answer(waiting)
        }));
    if model == Phase::Lost {
        let (sender, stream) = follow(running);
        link = sender;
        *b.observation.lock().unwrap() = Some(stream);
        clock.advance(Duration::from_secs(30));
    } else {
        held.unwrap().notify_one();
    }
    expect_phase!(Phase::Live);
    assert!(!link.is_closed());
    let state = source.lock();
    assert_eq!(
        state
            .attachment
            .as_ref()
            .unwrap()
            .projection
            .running_turn_id(),
        running.then_some("returned")
    );
    let slot = state.core.approvals(&target).unwrap();
    if unsupported {
        assert!(slot.fresh_items().is_none());
        mark(17);
    } else {
        assert_eq!(slot.fresh_items().unwrap().len(), usize::from(waiting));
        mark(16);
    }
}
#[test]
fn recovery_histories_converge_when_the_server_becomes_quiet() {
    let mut reach = ReachTracker::new(&BRANCHES);
    let mut counts = [0usize; 18];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| {
        let actions = (0..24)
            .map(|_| case.draw(draw::integers::<usize>().max_value(11)))
            .collect::<Vec<_>>();
        let unsupported = case.draw(draw::booleans());
        runtime.block_on(history(&actions, unsupported, |i| {
            reach.mark(BRANCHES[i]);
            counts[i] += 1;
        }));
    })
    .settings(campaign_settings("chat return", 500))
    .run();
    eprintln!("return reach {counts:?}");
    reach.assert_all_reached();
    assert!(counts.into_iter().all(|count| count >= 5));
}

#[tokio::test]
async fn every_return_step_times_out_and_retries_without_a_key() {
    for step in ["dial", "snapshot", "page", "approvals", "unavailable"] {
        let (mut source, b) = setup();
        let clock = Arc::new(follow_clock::FollowClock::default());
        source.clock = clock.clone();
        open(&source).await;
        let target = source.lock().focused.clone().unwrap();
        let mut updates = source.attached.subscribe();
        updates.mark_changed();
        *b.observation.lock().unwrap() =
            Some(stream::iter([Ok(Event::Ended(EndReason::Lost))]).boxed());
        let task = source.follow_sessions(updates);
        tokio::pin!(task);
        assert!(poll!(&mut task).is_pending());
        clock.assert_lost(false);
        let (before, first) = if step == "snapshot" {
            let (tx, rx) = mpsc::unbounded_channel();
            let quiet: ObservationStream = stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|item| (Ok(item), rx))
            })
            .boxed();
            (tx, quiet)
        } else {
            follow(true)
        };
        *b.observation.lock().unwrap() = Some(first);
        match step {
            "dial" => b.hold_dial.store(true, SeqCst),
            "page" => b.hold_page.store(true, SeqCst),
            "approvals" => *b.hold_next_list.lock().unwrap() = Some(Arc::default()),
            "unavailable" => b.approval_replies.lock().unwrap().push_back(Some(
                SessionApprovalsReply::Unavailable {
                    reason: "temporary".into(),
                },
            )),
            _ => {}
        }
        clock.advance(Duration::from_secs(1));
        assert!(poll!(&mut task).is_pending());
        if step != "unavailable" {
            let expected = if step == "dial" {
                Phase::Lost
            } else {
                Phase::Returning
            };
            assert_eq!(phase(&source), expected, "{step}");
            if step == "dial" {
                clock.assert_lost(true);
            }
            let budget = if step == "approvals" {
                Duration::from_secs(5)
            } else {
                METADATA_CALL_BUDGET
            };
            clock.advance(budget - Duration::from_millis(1));
            assert!(poll!(&mut task).is_pending());
            assert_eq!(phase(&source), expected);
            clock.advance(Duration::from_millis(1));
            assert!(poll!(&mut task).is_pending());
        }
        if matches!(step, "approvals" | "unavailable") {
            assert_eq!(phase(&source), Phase::Live);
            assert!(!before.is_closed());
            b.approval_replies
                .lock()
                .unwrap()
                .push_back(Some(answer(true)));
            clock.advance(Duration::from_secs(1));
            assert!(poll!(&mut task).is_pending());
            assert_eq!(
                source
                    .lock()
                    .core
                    .approvals(&target)
                    .unwrap()
                    .fresh_items()
                    .unwrap()
                    .len(),
                1
            );
            continue;
        }
        assert_eq!(phase(&source), Phase::Lost, "{step}");
        clock.assert_lost(false);
        b.hold_page.store(false, SeqCst);
        b.hold_dial.store(false, SeqCst);
        let (_after, healthy) = follow(false);
        *b.observation.lock().unwrap() = Some(healthy);
        b.approval_replies
            .lock()
            .unwrap()
            .push_back(Some(answer(true)));
        clock.advance(Duration::from_secs(2));
        assert!(poll!(&mut task).is_pending());
        assert_eq!(phase(&source), Phase::Live, "{step}");
        assert!(before.is_closed());
        let state = source.lock();
        assert_eq!(
            state
                .attachment
                .as_ref()
                .unwrap()
                .projection
                .running_turn_id(),
            None
        );
        assert_eq!(
            state
                .core
                .approvals(&target)
                .unwrap()
                .fresh_items()
                .unwrap()
                .len(),
            1
        );
    }
}

async fn slow_requests(returning: bool, hint: bool) {
    let (mut source, b) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    source.clock = clock.clone();
    open(&source).await;
    let target = source.lock().focused.clone().unwrap();
    let mut updates = source.attached.subscribe();
    updates.mark_changed();
    let (tx, stream) = follow(true);
    *b.observation.lock().unwrap() = Some(stream);
    if returning {
        assert!(source.retry_lost(&target));
    }
    let hold = Arc::new(Notify::new());
    *b.hold_next_list.lock().unwrap() = Some(hold.clone());
    let before = b.approval_calls.load(SeqCst);
    let mut task = std::pin::pin!(source.follow_sessions(updates));
    assert!(poll!(&mut task).is_pending());
    assert_eq!(b.approval_calls.load(SeqCst), before + 1);
    if hint {
        b.approval_replies
            .lock()
            .unwrap()
            .extend([Some(answer(false)), Some(answer(true))]);
        tx.send(Event::Live {
            cursor: Cursor {
                epoch: 7,
                sequence: 2,
            },
            record: OrderedRecord {
                sequence: 2,
                event: TranscriptEvent::ApprovalsChanged,
            },
        })
        .unwrap();
        assert!(poll!(&mut task).is_pending());
        hold.notify_one();
        assert!(poll!(&mut task).is_pending());
    } else {
        clock.advance(Duration::from_millis(4999));
        assert!(poll!(&mut task).is_pending());
        if returning {
            assert_eq!(phase(&source), Phase::Returning);
        }
        clock.advance(Duration::from_millis(1));
        assert!(poll!(&mut task).is_pending());
        assert_eq!(phase(&source), Phase::Live);
        assert!(matches!(
            source.lock().core.approvals(&target).unwrap().state,
            agstui_driving_core::ApprovalListState::Unavailable { .. }
        ));
        b.approval_replies
            .lock()
            .unwrap()
            .push_back(Some(answer(true)));
        clock.advance(Duration::from_secs(1));
        assert!(poll!(&mut task).is_pending());
    }
    assert_eq!(phase(&source), Phase::Live);
    assert!(!tx.is_closed());
    assert_eq!(b.approval_calls.load(SeqCst), before + 2);
    assert_eq!(
        source
            .lock()
            .core
            .approvals(&target)
            .unwrap()
            .fresh_items()
            .unwrap()
            .len(),
        1
    );
}
#[tokio::test]
async fn first_open_requests_have_their_own_deadline() {
    slow_requests(false, false).await;
}
#[tokio::test]
async fn return_requests_have_their_own_deadline() {
    slow_requests(true, false).await;
}
#[tokio::test]
async fn return_hint_reads_again_on_the_open_stream() {
    slow_requests(true, true).await;
}

#[tokio::test]
async fn return_preserves_history_and_publishes_the_missed_row() {
    let (source, b) = setup();
    b.newest_order.store(6, SeqCst);
    assert!(source.refresh_sessions().await);
    assert!(source.open_session("ses_demo").await);
    crate::opencode_transport::tests::get(&source, "session/ses_demo/message").await;
    let target = source.lock().focused.clone().unwrap();
    let mut rx = source.events.subscribe();
    for newest in [6, 7, 15] {
        let generation = source.lock().generation;
        source
            .apply_event(generation, Event::Ended(EndReason::Lost))
            .unwrap();
        b.newest_order.store(newest, SeqCst);
        let (_tx, mut stream) = follow(false);
        source
            .restore_follow(generation, &target, &mut stream, &Arc::default(), None)
            .await
            .unwrap();
        assert_eq!(source.take_history_replacement("ses_demo"), newest == 15);
        let mut seen = false;
        while let Ok(frame) = rx.try_recv() {
            seen |= String::from_utf8_lossy(&frame).contains("m7");
        }
        if newest == 7 {
            assert!(seen);
        }
    }
}
#[tokio::test]
async fn return_retries_failed_choices_without_another_list() {
    let (mut source, b) =
        crate::opencode_transport::tests::setup_with_backend(crate::route_backend::Backend {
            extra_sessions: 7,
            ..Default::default()
        });
    let clock = Arc::new(ManualLinkClock::new());
    source.clock = clock.clone();
    open(&source).await;
    let target = source.lock().focused.clone().unwrap();
    let tabs = std::iter::once("ses_demo".to_owned())
        .chain((1..8).map(|n| format!("ses_{n}")))
        .collect::<Vec<_>>();
    source.watch_tabs(&tabs, Some("ses_demo".to_owned()));
    let generation = source.lock().generation;
    source
        .apply_event(generation, Event::Ended(EndReason::Lost))
        .unwrap();
    let before = b.catalog_reads.load(SeqCst);
    let lists = b.directory_reads.load(SeqCst);
    let pages = b.page_calls.load(SeqCst);
    let requests = b.approval_calls.load(SeqCst);
    let (_tx, mut stream) = follow(false);
    source
        .restore_follow(generation, &target, &mut stream, &Arc::default(), None)
        .await
        .unwrap();
    for attempt in 1..=4 {
        tokio::task::yield_now().await;
        assert_eq!(b.catalog_reads.load(SeqCst), before + attempt);
        assert_eq!(b.directory_reads.load(SeqCst), lists + 1);
        assert_eq!(b.page_calls.load(SeqCst), pages + 1);
        assert_eq!(b.approval_calls.load(SeqCst), requests + 1);
        if attempt == 3 {
            *b.catalog_override.lock().unwrap() = crate::session_settings::tests::driver().catalog;
        }
        assert_eq!(phase(&source), Phase::Live);
        clock.advance(Duration::from_secs(1 << (attempt - 1)));
    }
    tokio::task::yield_now().await;
    assert_eq!(b.catalog_reads.load(SeqCst), before + 4);
    assert!(source.lock().selection.current.is_some());
}

#[path = "router_restart_test.rs"]
mod router_restart;

#[path = "search_return_test.rs"]
mod search_return;
