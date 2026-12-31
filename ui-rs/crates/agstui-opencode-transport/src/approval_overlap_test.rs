//! Drive the real follow and serialized approval reads with a clock-controlled Central.
use super::{hint, open, setup};
use crate::{SwitchboardTransport, route_backend::Backend};
use agentstudio_gateway_contract::{
    local_approval_wire::{GatewayWaitingApproval, SessionApprovalsReply},
    observation_records::{Cursor, SessionObservation as Event},
};
use agentstudio_test_support::{ManualLinkClock, ReachTracker, campaign_settings};
use futures_util::{FutureExt, StreamExt, stream};
use hegel::{Hegel, generators as draw};
use std::{
    pin::Pin,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::sync::{Notify, mpsc};

struct Watch {
    client: SwitchboardTransport,
    central: Arc<Backend>,
    clock: Arc<ManualLinkClock>,
    feed: mpsc::UnboundedSender<Event>,
    following: Pin<Box<dyn Future<Output = Result<(), String>>>>,
    sequence: u64,
}

fn ready(ids: &[usize]) -> SessionApprovalsReply {
    SessionApprovalsReply::Ready {
        items: ids
            .iter()
            .map(|id| GatewayWaitingApproval::NotShown {
                request_id: format!("r{id}"),
            })
            .collect(),
    }
}

impl Watch {
    async fn new() -> Self {
        let (mut client, central) = setup();
        let clock = Arc::new(ManualLinkClock::new());
        client.clock = clock.clone();
        open(&client).await;
        let (feed, rx) = mpsc::unbounded_channel();
        *central.observation.lock().unwrap() = Some(
            stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|frame| (Ok(frame), rx))
            })
            .boxed(),
        );
        let mut updates = client.attached.subscribe();
        updates.mark_changed();
        let reader = client.clone();
        let following = Box::pin(async move { reader.follow_sessions(updates).await });
        feed.send(Event::SnapshotEnd(Cursor {
            epoch: 9,
            sequence: 0,
        }))
        .unwrap();
        Self {
            client,
            central,
            clock,
            feed,
            following,
            sequence: 0,
        }
    }
    fn hold_next(&self) -> Arc<Notify> {
        let hold = Arc::new(Notify::new());
        *self.central.hold_next_list.lock().unwrap() = Some(hold.clone());
        hold
    }
    fn hint(&mut self) {
        self.sequence += 1;
        self.feed.send(hint(self.sequence)).unwrap();
    }
    fn calls(&self) -> usize {
        self.central.approval_calls.load(Ordering::SeqCst)
    }
    fn poll(&mut self, ms: u64, reply: Option<SessionApprovalsReply>) -> usize {
        let calls = self.calls();
        self.clock.advance(Duration::from_millis(ms));
        // A held call and the one queued behind it can both settle in this poll.
        *self.central.approval_replies.lock().unwrap() = [reply.clone(), reply].into();
        assert!(self.following.as_mut().now_or_never().is_none());
        self.calls() - calls
    }
    fn visible(&self, expected: &[usize]) {
        let state = self.client.lock();
        let slot = state
            .core
            .approvals(state.focused.as_ref().unwrap())
            .unwrap();
        let ids: Vec<_> = slot
            .fresh_items()
            .unwrap()
            .iter()
            .map(|row| row.request_id())
            .collect();
        assert_eq!(
            ids,
            expected
                .iter()
                .map(|id| format!("r{id}"))
                .collect::<Vec<_>>()
        );
    }
    fn full_schedule(&mut self) {
        for delay in [1000, 2000, 4000, 8000, 15000] {
            assert_eq!(
                self.poll(delay, Some(ready(&[1, 2]))),
                1,
                "after {delay} ms"
            );
            self.visible(&[1, 2]);
        }
        assert_eq!(self.poll(60000, None), 0);
    }
}

#[tokio::test]
async fn second_request_during_initial_read_cannot_be_hidden_by_the_first() {
    let mut watch = Watch::new().await;
    let hold = watch.hold_next();
    assert_eq!(watch.poll(0, None), 1);
    watch.hint();
    assert_eq!(watch.poll(0, None), 0);
    hold.notify_one();
    assert_eq!(watch.poll(0, Some(ready(&[1]))), 1);
    watch.visible(&[1]);
    watch.full_schedule();
}

#[tokio::test]
async fn recovering_from_a_failed_list_does_not_prove_the_request_arrived() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, None), 1);
    watch.hint();
    assert_eq!(watch.poll(0, Some(ready(&[1]))), 1);
    watch.visible(&[1]);
    watch.full_schedule();
}

#[tokio::test]
async fn second_hint_during_the_first_requests_read_runs_all_five_steps() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    let hold = watch.hold_next();
    watch.hint();
    assert_eq!(watch.poll(0, None), 1);
    watch.hint();
    assert_eq!(watch.poll(100, None), 0);
    hold.notify_one();
    assert_eq!(watch.poll(0, Some(ready(&[1]))), 1);
    watch.visible(&[1]);
    watch.full_schedule();
}

#[tokio::test]
async fn hints_a_hundred_ms_apart_find_a_request_published_three_seconds_later() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    watch.hint();
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    watch.hint();
    assert_eq!(watch.poll(100, Some(ready(&[1]))), 1);
    watch.visible(&[1]);
    assert_eq!(watch.poll(999, None), 0);
    assert_eq!(watch.poll(1, Some(ready(&[1]))), 1);
    assert_eq!(watch.poll(1999, None), 0);
    assert_eq!(watch.poll(1, Some(ready(&[1, 2]))), 1);
    watch.visible(&[1, 2]);
    for delay in [4000, 8000, 15000] {
        assert_eq!(watch.poll(delay, Some(ready(&[1, 2]))), 1);
    }
    assert_eq!(watch.poll(30000, None), 0);
}

#[tokio::test]
async fn a_single_known_list_change_can_end_the_schedule() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    watch.hint();
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    assert_eq!(watch.poll(1000, Some(ready(&[1]))), 1);
    watch.visible(&[1]);
    assert_eq!(watch.poll(2000, None), 0);
}

#[tokio::test]
async fn waiting_for_the_lock_without_a_newer_answer_still_reads_for_requests() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    let target = watch.client.lock().focused.clone().unwrap();
    let lock = watch.client.approval_refresh.lock().await;
    let mut manual = std::pin::pin!(watch.client.refresh_visible_approvals(&target, 1));
    assert!(futures_util::poll!(&mut manual).is_pending());
    drop(lock);
    *watch.central.approval_replies.lock().unwrap() = [Some(ready(&[1]))].into();
    manual.await;
    assert_eq!(watch.calls(), 2);
    watch.visible(&[1]);
}

#[tokio::test]
async fn a_repeat_reply_cannot_restore_a_request_decided_while_it_was_in_flight() {
    use agentstudio_gateway_contract::local_approval_wire::{
        ApprovalDecideReply, GatewayApprovalAnswer,
    };
    use agstui_driving_core::DecisionKey;
    let mut watch = Watch::new().await;
    let offer: SessionApprovalsReply =
        serde_json::from_value(serde_json::json!({"status":"ready","items":[
            {"kind":"providerApproval","requestId":"r1","title":"Read","options":[
                {"id":1,"label":"Once","effect":"allow","lasts":"thisRequest","allowAlways":false}
            ]}
        ]}))
        .unwrap();
    assert_eq!(watch.poll(0, Some(offer.clone())), 1);
    watch.hint();
    assert_eq!(watch.poll(0, Some(offer.clone())), 1);
    let hold = watch.hold_next();
    assert_eq!(watch.poll(1000, None), 1);
    watch.visible(&[1]);
    let target = watch.client.lock().focused.clone().unwrap();
    let key = DecisionKey {
        target,
        request_id: "r1".into(),
    };
    let answer = GatewayApprovalAnswer::Approval { option_id: 1 };
    assert_eq!(
        watch.client.submit_answer(key, answer, None).await,
        Some(ApprovalDecideReply::SavedDecision {})
    );
    watch.visible(&[]);
    hold.notify_one();
    assert_eq!(watch.poll(0, Some(offer)), 0);
    watch.visible(&[]);
    assert_eq!(watch.central.answers.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_hint_queued_behind_the_read_lock_has_no_exclusive_baseline() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    let client = watch.client.clone();
    let lock = client.approval_refresh.lock().await;
    watch.hint();
    assert_eq!(watch.poll(0, None), 0);
    drop(lock);
    assert_eq!(watch.poll(0, Some(ready(&[1]))), 1);
    watch.full_schedule();
}

#[test]
fn every_request_published_by_the_final_successful_read_is_visible() {
    let labels = [
        "overlap", "failure", "delayed", "single", "early", "partial", "late",
    ];
    let mut counts = [0usize; 7];
    let mut reached = ReachTracker::new(&labels);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| {
        runtime.block_on(async {
            let mut watch = Watch::new().await;
            let mut hit = [false; 7];
            let mut publications = Vec::new();
            let mut time = 0;
            // Each request has its own publication time. The final lookup
            // succeeds because a failed reply cannot establish visibility.
            let count = case.draw(draw::integers::<usize>().min_value(1).max_value(8));
            let mut read = |watch: &mut Watch, elapsed: u64, visible: &[usize], may_fail: bool| {
                let fail = may_fail && case.draw(draw::booleans());
                let calls = watch.poll(elapsed, (!fail).then(|| ready(visible)));
                assert!(calls <= 1);
                if calls == 1 {
                    if fail {
                        hit[1] = true;
                    } else {
                        watch.visible(visible);
                        hit[5] |= !visible.is_empty() && visible.len() < count;
                    }
                }
                calls
            };
            assert_eq!(read(&mut watch, 0, &[], true), 1);
            let visible_at = |at: u64, times: &[u64]| {
                times
                    .iter()
                    .enumerate()
                    .filter(|(_, when)| **when <= at)
                    .map(|(index, _)| index + 1)
                    .collect::<Vec<_>>()
            };
            let mut overlap = false;
            let mut delayed = false;
            let mut immediate = false;
            let mut late = false;
            let mut shown = Vec::new();
            for id in 1..=count {
                let elapsed = case.draw(draw::integers::<u64>().max_value(999));
                time += elapsed;
                let delay = if case.draw(draw::booleans()) {
                    0
                } else {
                    case.draw(draw::integers::<u64>().max_value(30_000))
                };
                publications.push(time + delay);
                watch.hint();
                shown = visible_at(time, &publications);
                assert_eq!(read(&mut watch, elapsed, &shown, true), 1);
                delayed |= delay > 0;
                immediate |= delay == 0;
                late |= delay > 15_000;
                // A later hint may arrive at any step of this schedule.
                let steps = if id == count {
                    5
                } else {
                    case.draw(draw::integers::<usize>().max_value(5))
                };
                overlap |= steps < 5;
                for elapsed in [1000, 2000, 4000, 8000, 15000].into_iter().take(steps) {
                    time += elapsed;
                    shown = visible_at(time, &publications);
                    read(&mut watch, elapsed, &shown, id != count || elapsed != 15000);
                }
            }
            assert_eq!(shown.len(), count);
            watch.visible(&shown);
            hit[0] = overlap;
            hit[2] = delayed;
            hit[3] = count == 1;
            hit[4] = immediate;
            hit[6] = late;
            for (i, visited) in hit.into_iter().enumerate() {
                if visited {
                    reached.mark(labels[i]);
                    counts[i] += 1;
                }
            }
        })
    })
    .settings(campaign_settings("overlapping approval hints", 1000))
    .run();
    eprintln!("{reached:?}");
    reached.assert_all_reached();
    assert!(counts.iter().all(|n| *n >= 10), "{counts:?}");
}

#[tokio::test]
async fn settings_then_prompt_after_a_large_directory_keeps_the_question_and_stops_only_on_change()
{
    use crate::opencode_transport::tests::{event, get, send, setup_with_backend};
    use agentstudio_gateway_contract::observation_records::{OrderedRecord, TranscriptEvent};
    use serde_json::json;
    for delayed in [false, true] {
        let mut backend = crate::session_settings::tests::driver();
        backend.extra_sessions = 82;
        let (mut client, central) = setup_with_backend(backend);
        let clock = Arc::new(ManualLinkClock::new());
        client.clock = clock.clone();
        let (feed, rx) = mpsc::unbounded_channel();
        *central.observation.lock().unwrap() = Some(
            stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|frame| (Ok(frame), rx))
            })
            .boxed(),
        );
        let mut events = send(&client, "event", None).await;
        event(&mut events, "server.connected").await;
        assert!(client.refresh_sessions().await);
        assert!(client.open_session("ses_demo").await);
        assert_eq!(
            send(
                &client,
                "session/ses_demo/prompt",
                Some(json!({"text":"first"}))
            )
            .await
            .status,
            200
        );
        assert!(client.refresh_sessions().await);
        get(&client, "session/ses_demo/message").await;
        central
            .approval_replies
            .lock()
            .unwrap()
            .push_back(Some(ready(&[])));
        feed.send(Event::SnapshotEnd(Cursor {
            epoch: 9,
            sequence: 0,
        }))
        .unwrap();
        event(&mut events, "switchboard.sessions.updated").await;
        assert_eq!(central.approval_calls.load(Ordering::SeqCst), 1);
        client.pick_mode("ses_demo", "Claude · Plan");
        assert_eq!(
            send(
                &client,
                "session/ses_demo/agent",
                Some(json!({"agent":"Claude · Plan"}))
            )
            .await
            .status,
            204
        );
        assert_eq!(
            send(
                &client,
                "session/ses_demo/model",
                Some(json!({"model":{"providerID":"claude","id":"a"}}))
            )
            .await
            .status,
            204
        );
        assert_eq!(
            send(
                &client,
                "session/ses_demo/prompt",
                Some(json!({"text":"ask me a question"}))
            )
            .await
            .status,
            200
        );
        assert_eq!(central.commands.lock().unwrap().len(), 2);
        assert_eq!(central.tools.lock().unwrap().len(), 1);
        feed.send(Event::Live {
            cursor: Cursor {
                epoch: 9,
                sequence: 1,
            },
            record: OrderedRecord {
                sequence: 1,
                event: TranscriptEvent::TurnStarted {
                    turn_id: "asked".into(),
                    input_id: "second".into(),
                },
            },
        })
        .unwrap();
        let question=SessionApprovalsReply::Ready{items:serde_json::from_value(json!([{"kind":"providerQuestion","requestId":"label","prompt":"Release label?","fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]}])).unwrap()};
        {
            let mut replies = central.approval_replies.lock().unwrap();
            if delayed {
                for _ in 0..5 {
                    replies.push_back(Some(ready(&[])));
                }
            }
            replies.push_back(Some(question));
        }
        feed.send(hint(2)).unwrap();
        let mut drain = || {
            while let Some(Some(frame)) = events.body.next().now_or_never() {
                frame.unwrap();
            }
        };
        // The 83 buffered rows can exhaust a single Tokio poll budget. Let the UI
        // yield before advancing the injected clock to the next deadline.
        tokio::task::yield_now().await;
        drain();
        assert_eq!(central.approval_calls.load(Ordering::SeqCst), 2);
        for (index, delay) in [1, 2, 4, 8, 15].into_iter().enumerate() {
            tokio::task::yield_now().await;
            clock.advance(Duration::from_secs(delay));
            drain();
            assert_eq!(
                central.approval_calls.load(Ordering::SeqCst),
                if delayed { 3 + index } else { 2 }
            );
        }
        assert!(client.connection().live());
        let state = client.lock();
        let slot = state
            .core
            .approvals(state.focused.as_ref().unwrap())
            .unwrap();
        assert_eq!(slot.fresh_items().unwrap()[0].request_id(), "label");
    }
}

#[tokio::test]
async fn a_failed_manual_read_recovers_without_a_new_follow_or_hint() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    let target = watch.client.lock().focused.clone().unwrap();
    *watch.central.approval_replies.lock().unwrap() = [Some(SessionApprovalsReply::Unavailable {
        reason: "Central unavailable".into(),
    })]
    .into();
    watch.client.refresh_visible_approvals(&target, 1).await;
    assert_eq!(watch.calls(), 2);
    assert!(
        watch
            .client
            .lock()
            .core
            .approvals(&target)
            .unwrap()
            .fresh_items()
            .is_none()
    );
    assert_eq!(
        watch.poll(0, Some(ready(&[3]))),
        0,
        "an unavailable reply must back off"
    );
    assert_eq!(watch.poll(999, Some(ready(&[3]))), 0);
    assert_eq!(
        watch.poll(1, Some(ready(&[3]))),
        1,
        "a manual failure left the follow asleep"
    );
    watch.visible(&[3]);
    assert_eq!(watch.poll(300_000, Some(ready(&[]))), 0);
}

#[tokio::test]
async fn closing_a_follow_during_the_slow_notice_does_not_launch_a_second_read() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    let target = watch.client.lock().focused.clone().unwrap();
    let _hold = watch.hold_next();
    watch.hint();
    assert_eq!(watch.poll(0, Some(ready(&[1]))), 1);
    let client = watch.client.clone();
    let mut manual = Box::pin(client.refresh_visible_approvals(&target, 1));
    assert!(manual.as_mut().now_or_never().is_none());
    assert_eq!(watch.poll(10_000, Some(ready(&[1]))), 0);
    assert!(manual.as_mut().now_or_never().is_none());
    assert!(client.approvals_slow());
    assert_eq!(watch.calls(), 2);
    // A shell can drop the event stream before the joined refresh task is dropped.
    drop(watch.following);
    let _ = manual.as_mut().now_or_never();
    assert_eq!(watch.central.approval_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn slow_notice_budget_starts_when_requests_open_before_first_poll() {
    let mut watch = Watch::new().await;
    assert_eq!(watch.poll(0, Some(ready(&[]))), 1);
    let target = watch.client.lock().focused.clone().unwrap();
    let _hold = watch.hold_next();
    watch.hint();
    assert_eq!(watch.poll(0, Some(ready(&[1]))), 1);
    let client = watch.client.clone();
    let mut manual = Box::pin(client.refresh_visible_approvals(&target, 1));
    // The UI can paint the open dialog before the worker polls its task.
    watch.clock.advance(Duration::from_secs(10));
    assert!(manual.as_mut().now_or_never().is_none());
    assert!(client.approvals_slow());
    assert_eq!(watch.calls(), 2);
}

#[tokio::test]
async fn approval_retries_stop_after_five_and_show_visible_notice() {
    let mut watch = Watch::new().await;
    let failed = Some(SessionApprovalsReply::Unavailable {
        reason: "offline".into(),
    });
    assert_eq!(watch.poll(0, failed.clone()), 1);
    for ms in [1000, 2000, 4000, 8000, 15000] {
        assert_eq!(watch.poll(ms, failed.clone()), 1, "retry after {ms}");
    }
    assert_eq!(watch.poll(900_000, failed), 0);
    assert_eq!(watch.calls(), 6);
    let target = watch.client.lock().focused.clone().unwrap();
    let notice = watch
        .client
        .lock()
        .core
        .approvals(&target)
        .unwrap()
        .retry_notice()
        .unwrap();
    assert!(notice.contains("approvals") && notice.contains("since") && notice.contains("/"));
    watch.hint();
    assert_eq!(watch.poll(0, Some(ready(&[2]))), 1);
    watch.visible(&[2]);
    assert!(
        !watch
            .client
            .lock()
            .core
            .approvals(&target)
            .unwrap()
            .retries_exhausted()
    );
}
