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

fn hint(sequence: u64) -> Event {
    Event::Live {
        cursor: Cursor { epoch: 9, sequence },
        record: agentstudio_gateway_contract::observation_records::OrderedRecord {
            sequence,
            event: TranscriptEvent::ApprovalsChanged,
        },
    }
}

#[tokio::test]
async fn only_a_hint_starts_retries_each_hint_restarts_and_detach_stops_them() {
    use std::sync::atomic::Ordering;
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let (feed, rx) = tokio::sync::mpsc::unbounded_channel();
    *backend.observation.lock().unwrap() = Some(
        stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|frame| (Ok(frame), rx))
        })
        .boxed(),
    );
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut following = std::pin::pin!(transport.follow_sessions(updates));
    let mut reads = |ms| {
        clock.advance(Duration::from_millis(ms));
        assert!(futures_util::FutureExt::now_or_never(following.as_mut()).is_none());
        backend.approval_calls.load(Ordering::SeqCst)
    };
    feed.send(Event::SnapshotEnd(Cursor {
        epoch: 9,
        sequence: 0,
    }))
    .unwrap();
    assert_eq!(reads(0), 1);
    assert_eq!(reads(60000), 1);
    feed.send(hint(1)).unwrap();
    assert_eq!(reads(0), 2);
    assert_eq!(reads(1000), 3);
    assert_eq!(reads(500), 3);
    feed.send(hint(2)).unwrap();
    assert_eq!(reads(0), 4);
    let mut count = 4;
    for delay in [1, 2, 4, 8, 15] {
        assert_eq!(reads(delay * 1000 - 1), count);
        count += 1;
        assert_eq!(reads(1), count);
    }
    assert_eq!(reads(120000), count);
    feed.send(hint(3)).unwrap();
    assert_eq!(reads(0), count + 1);
    transport.detach();
    assert_eq!(reads(1000), count + 1);
}

#[tokio::test]
async fn a_hint_waits_for_the_list_budget_then_retries_failures_until_a_change() {
    use crate::{opencode_transport::tests::setup_with_backend, route_backend::Backend};
    use agentstudio_gateway_contract::local_approval_wire::SessionApprovalsReply;
    use agstui_driving_core::ApprovalListState;
    use std::sync::atomic::Ordering;
    let (mut transport, backend) = setup_with_backend(Backend {
        first_approval_release: Some(Default::default()),
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let target = transport.lock().focused.clone().unwrap();
    let (feed, rx) = tokio::sync::mpsc::unbounded_channel();
    *backend.observation.lock().unwrap() = Some(
        stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|frame| (Ok(frame), rx))
        })
        .boxed(),
    );
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut following = std::pin::pin!(transport.follow_sessions(updates));
    let mut reads = |ms| {
        clock.advance(Duration::from_millis(ms));
        assert!(futures_util::FutureExt::now_or_never(following.as_mut()).is_none());
        backend.approval_calls.load(Ordering::SeqCst)
    };
    feed.send(Event::SnapshotEnd(Cursor {
        epoch: 9,
        sequence: 0,
    }))
    .unwrap();
    assert_eq!(reads(0), 1);
    feed.send(hint(1)).unwrap();
    assert_eq!(reads(0), 1);
    assert_eq!(reads(4999), 1);
    backend.approval_replies.lock().unwrap().extend([
        None,
        Some(SessionApprovalsReply::Unavailable {
            reason: "Central away".into(),
        }),
        Some(SessionApprovalsReply::Ready { items: vec![] }),
    ]);
    assert_eq!(reads(1), 2);
    let state = || {
        transport
            .lock()
            .core
            .approvals(&target)
            .unwrap()
            .state
            .clone()
    };
    assert!(matches!(state(), ApprovalListState::Unavailable { .. }));
    assert_eq!(reads(1000), 3);
    assert!(matches!(state(), ApprovalListState::Unavailable { .. }));
    assert_eq!(reads(2000), 4);
    assert_eq!(reads(4000), 5);
    assert!(matches!(state(),ApprovalListState::Ready{items,..} if items.len()==2));
    // The hint overlapped the initial read, so even a changed answer
    // cannot stop its last two scheduled reads.
    assert_eq!(reads(8000), 6);
    assert_eq!(reads(15000), 7);
    assert_eq!(reads(60000), 7);
    feed.send(hint(2)).unwrap();
    assert_eq!(reads(0), 8);
    backend
        .approval_replies
        .lock()
        .unwrap()
        .push_back(Some(SessionApprovalsReply::Ready { items: vec![] }));
    transport.refresh_approvals().await;
    assert_eq!(reads(1000), 9, "manual refresh already changed the list");
}

#[tokio::test]
async fn manual_review_joins_an_initial_read_and_timeout_is_not_an_empty_list() {
    use crate::{opencode_transport::tests::setup_with_backend, route_backend::Backend};
    use agstui_driving_core::ApprovalListState;
    use std::sync::atomic::Ordering;
    let (mut transport, backend) = setup_with_backend(Backend {
        first_approval_release: Some(Default::default()),
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let target = transport.lock().focused.clone().unwrap();
    let mut initial = std::pin::pin!(transport.refresh_approvals());
    assert!(futures_util::poll!(&mut initial).is_pending());
    // The first read is in flight. The dialog has seen no answer yet.
    let mut manual = std::pin::pin!(transport.refresh_visible_approvals(&target, 0));
    assert!(futures_util::poll!(&mut manual).is_pending());
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 1);
    clock.advance(Duration::from_secs(65));
    initial.await;
    manual.await;
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        transport.lock().core.approvals(&target).unwrap().state,
        ApprovalListState::Unavailable { .. }
    ));
    transport.refresh_visible_approvals(&target, 1).await;
    assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        transport
            .lock()
            .core
            .approvals(&target)
            .unwrap()
            .fresh_items()
            .unwrap()
            .len(),
        2
    );
}

#[path = "approval_overlap_test.rs"]
mod approval_overlap;

#[tokio::test]
async fn every_transient_follow_end_rereads_the_page_after_readmission() {
    use agstui_driving_core::BackendError;
    use std::sync::atomic::Ordering;
    for end in [
        EndReason::Completed,
        EndReason::Continue,
        EndReason::StartAgain,
        EndReason::Cancelled,
        EndReason::Closed,
        EndReason::Stop,
        EndReason::NotAdmitted,
        EndReason::Lost,
    ]
    .map(|r| Some(Ok(Event::Ended(r))))
    .into_iter()
    .chain([
        None,
        Some(Err(BackendError::TimedOut {
            budget: METADATA_CALL_BUDGET,
        })),
        Some(Err(BackendError::Transport {
            message: "unavailable".into(),
        })),
        Some(Err(BackendError::Transport {
            message: crate::gateway_envelope::ROUTER_UNREACHABLE.into(),
        })),
    ]) {
        let revoked = matches!(end, Some(Ok(Event::Ended(EndReason::NotAdmitted))));
        let router = matches!(&end,Some(Err(err)) if crate::follow_recovery::router_down(err));
        let (mut transport, backend) = setup();
        let clock = Arc::new(ManualLinkClock::new());
        transport.clock = clock.clone();
        open(&transport).await;
        let mut updates = transport.attached.subscribe();
        updates.mark_changed();
        *backend.observation.lock().unwrap() = Some(stream::iter(end).boxed());
        let mut following = std::pin::pin!(transport.follow_sessions(updates));
        assert!(futures_util::poll!(&mut following).is_pending());
        assert_eq!(transport.router_unreachable(), router);
        assert_eq!(transport.with_projection(|p| p.revoked()), Some(revoked));
        let before = backend.page_calls.load(Ordering::SeqCst);
        *backend.observation.lock().unwrap() = Some(
            stream::iter([Ok(Event::SnapshotEnd(Cursor {
                epoch: 10,
                sequence: 1,
            }))])
            .chain(stream::pending())
            .boxed(),
        );
        clock.advance(Duration::from_secs(1));
        assert!(futures_util::poll!(&mut following).is_pending());
        assert!(backend.observation.lock().unwrap().is_none());
        assert_eq!(transport.with_projection(|p| p.revoked()), Some(false));
        assert_eq!(backend.page_calls.load(Ordering::SeqCst), before + 1);
        assert_eq!(transport.lost_at_ms(), None);
        assert!(!transport.router_unreachable());
    }
}

#[tokio::test]
async fn status_after_router_loss_uses_the_original_id_and_never_resubmits() {
    use crate::{
        opencode_transport::tests::{send, setup_with_backend},
        route_backend::Backend,
    };
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandOutcome as Outcome, SessionCommandResult, UnknownCommandCause,
    };
    for outcome in [
        Outcome::OnRecord { receipt: 2 },
        Outcome::NotAdmitted,
        Outcome::UnknownCommand,
        Outcome::OnRecord { receipt: 3 },
        Outcome::CannotTellYet,
    ] {
        let (t, b) = setup_with_backend(Backend {
            command_reply: Some((
                Outcome::Unknown {
                    cause: UnknownCommandCause::RouterUnavailable,
                },
                None,
            )),
            ..Default::default()
        });
        open(&t).await;
        let target = t.lock().focused.clone().unwrap();
        let gen_id = t.lock().generation;
        assert_eq!(
            send(&t, "session/ses_demo/prompt", Some(json!({"text":"once"})))
                .await
                .status,
            409
        );
        assert!(t.router_unreachable());
        let command_id = b.commands.lock().unwrap()[0].request["requestId"]
            .as_str()
            .unwrap()
            .to_owned();
        *b.status_reply.lock().unwrap() = Some(SessionCommandResult {
            command_id: command_id.clone(),
            outcome: outcome.clone(),
            returned_text: (outcome == Outcome::NotAdmitted).then(|| "once".into()),
            router_reply: (outcome == Outcome::OnRecord { receipt: 3 }).then(
                || json!({"kind":"answered","ending":{"kind":"refused","reason":"sessionClosed"}}),
            ),
        });
        let mut stream: agstui_driving_core::ObservationStream =
            stream::iter([Ok(Event::SnapshotEnd(Cursor {
                epoch: 10,
                sequence: 1,
            }))])
            .chain(stream::pending())
            .boxed();
        t.restore_follow(gen_id, &target, &mut stream, &Arc::default(), None)
            .await
            .unwrap();
        tokio::task::yield_now().await;
        assert!(b.status_reply.lock().unwrap().is_none());
        assert_eq!(b.commands.lock().unwrap().len(), 1);
        assert_eq!(
            t.take_undelivered("ses_demo").map(|(text, reason)| {
                assert!(!reason.unwrap().is_empty());
                text
            }),
            matches!(
                outcome,
                Outcome::NotAdmitted | Outcome::OnRecord { receipt: 3 }
            )
            .then(|| "once".to_owned())
        );
        assert!(t.take_undelivered("ses_demo").is_none());
        assert_eq!(
            t.lock().core.commands()[&command_id].lifecycle,
            agstui_driving_core::CommandLifecycle::Wire(outcome)
        );
    }
}

#[tokio::test]
async fn healthy_status_retry_never_resubmits_and_returns_a_refusal_once() {
    use crate::{
        opencode_transport::tests::{send, setup_with_backend},
        route_backend::Backend,
    };
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandOutcome as Outcome, SessionCommandResult,
    };
    let (mut t, b) = setup_with_backend(Backend {
        command_reply: Some((Outcome::CannotTellYet, None)),
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    assert_eq!(
        send(
            &t,
            "session/ses_demo/prompt",
            Some(json!({"text":"original"}))
        )
        .await
        .status,
        409
    );
    let command_id = b.commands.lock().unwrap()[0].request["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    for (seconds, outcome) in [
        (1, Outcome::CannotTellYet),
        (2, Outcome::UnknownCommand),
        (4, Outcome::NotAdmitted),
    ] {
        tokio::task::yield_now().await;
        assert!(t.take_undelivered("ses_demo").is_none());
        *b.status_reply.lock().unwrap() = Some(SessionCommandResult {
            command_id: command_id.clone(),
            outcome,
            returned_text: None,
            router_reply: None,
        });
        clock.advance(Duration::from_millis(seconds * 1000 - 1));
        tokio::task::yield_now().await;
        assert!(b.status_reply.lock().unwrap().is_some());
        clock.advance(Duration::from_millis(1));
        tokio::task::yield_now().await;
        assert!(b.status_reply.lock().unwrap().is_none());
    }
    let (text, reason) = t.take_undelivered("ses_demo").unwrap();
    assert_eq!(text, "original");
    assert!(reason.unwrap().contains("admitted"));
    assert!(t.take_undelivered("ses_demo").is_none());
    assert_eq!(b.commands.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_unknown_gateway_id_exhausts_only_status_queries_without_returning_the_prompt() {
    use crate::{
        opencode_transport::tests::{send, setup_with_backend},
        route_backend::Backend,
    };
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandOutcome as Outcome, SessionCommandResult,
    };
    let (mut t, b) = setup_with_backend(Backend {
        command_reply: Some((Outcome::UnknownCommand, None)),
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    assert_eq!(
        send(
            &t,
            "session/ses_demo/prompt",
            Some(json!({"text":"one copy"}))
        )
        .await
        .status,
        409
    );
    let id = b.commands.lock().unwrap()[0].request["requestId"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::task::yield_now().await;
    for delay in [1, 2, 4, 8, 16, 30, 60] {
        *b.status_reply.lock().unwrap() = Some(SessionCommandResult {
            command_id: id.clone(),
            outcome: Outcome::UnknownCommand,
            returned_text: Some("one copy".into()),
            router_reply: None,
        });
        clock.advance(Duration::from_secs(delay));
        tokio::task::yield_now().await;
        assert_eq!(b.status_reply.lock().unwrap().is_some(), delay == 60);
        assert!(t.take_undelivered("ses_demo").is_none());
        assert_eq!(b.commands.lock().unwrap().len(), 1);
    }
}

#[path = "follow_backoff_test.rs"]
mod backoff;

#[path = "account_transport/account_follow_test.rs"]
mod account_follow;
