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
async fn waiting_for_the_lock_without_a_newer_answer_still_reads_for_f7() {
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
