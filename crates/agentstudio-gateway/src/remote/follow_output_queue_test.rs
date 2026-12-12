use std::collections::VecDeque;

use agentstudio_link_wire::{EventNumber, RouterFrame, wire_limits::MAX_ROUTER_FRAME_BYTES};
use futures_util::FutureExt;
use hegel::generators as gs;

use super::*;
use crate::session::seeded_campaign::run_seeded_campaign;

const SLOT: usize = size_of::<GatewayOutput>();

fn frame_output(size: usize, saved: bool) -> GatewayOutput {
    let frame = RouterFrame::new(vec![b'x'; size]).unwrap();
    if saved {
        GatewayOutput::LiveEvent {
            event: EventNumber(1),
            frame,
        }
    } else {
        GatewayOutput::LivePiece { frame }
    }
}

enum Action {
    Push { payload_len: usize, saved: bool },
    Pop,
    Stop(FollowStop),
    DropSender,
    DropReceiver,
}

fn draw_action(case: &hegel::TestCase, max_payload: usize) -> Action {
    match case.draw(gs::integers::<u8>().max_value(19)) {
        0..=10 => Action::Push {
            payload_len: case.draw(gs::integers::<usize>().max_value(max_payload)),
            saved: case.draw(gs::booleans()),
        },
        11..=14 => Action::Pop,
        15 => Action::Stop(FollowStop::Replaced),
        16 => Action::Stop(FollowStop::Lost),
        17 => Action::Stop(FollowStop::NotAdmitted),
        18 => Action::DropSender,
        _ => Action::DropReceiver,
    }
}

#[derive(Default)]
struct Backlog {
    frames: VecDeque<(GatewayOutput, usize)>,
}

impl Backlog {
    fn bytes(&self) -> usize {
        self.frames.iter().map(|(_, payload)| SLOT + payload).sum()
    }

    fn check(&self, bytes: &AtomicUsize, limits: FollowQueueLimits) {
        assert_eq!(bytes.load(Ordering::Relaxed), self.bytes());
        assert!(self.bytes() <= limits.max_bytes);
        assert!(self.frames.len() <= limits.max_items);
    }

    fn pop(&mut self, receiver: &mut FollowQueueReceiver) {
        match self.frames.pop_front() {
            Some((expected, _)) => {
                let Some(FollowDelivery::Output(actual)) = receiver.recv().now_or_never() else {
                    panic!("queued frame was not ready");
                };
                assert_eq!(actual, expected);
            }
            None => assert!(receiver.recv().now_or_never().is_none()),
        }
    }
}

fn assert_stop(sender: FollowQueueSender, mut receiver: FollowQueueReceiver, reason: FollowStop) {
    let bytes = sender.queued_bytes.clone();
    sender.stop(reason);
    assert!(
        matches!(receiver.recv().now_or_never(), Some(FollowDelivery::Stopped(actual)) if actual == reason)
    );
    assert_eq!(bytes.load(Ordering::Relaxed), 0);
}

/// Return a reach label only for the action that actually terminated this generated history.
fn run_history(
    case: &hegel::TestCase,
    limits: FollowQueueLimits,
    max_payload: usize,
) -> Option<&'static str> {
    let (sender, mut receiver) = follow_queue(limits);
    let bytes = sender.queued_bytes.clone();
    let mut model = Backlog::default();
    for _ in 0..case.draw(gs::integers::<usize>().min_value(1).max_value(64)) {
        match draw_action(case, max_payload) {
            Action::Push { payload_len, saved } => {
                let frame = frame_output(payload_len, saved);
                let result = sender.try_push(frame.clone());
                let over_bytes = model.bytes() + SLOT + payload_len > limits.max_bytes;
                let over_items = model.frames.len() == limits.max_items;
                if over_bytes || over_items {
                    assert_eq!(result, Err(FollowStop::Lag));
                    model.check(&bytes, limits);
                    assert_stop(sender, receiver, FollowStop::Lag);
                    // Only an isolated bottleneck proves which cap rejected the frame.
                    return match (over_items, over_bytes) {
                        (true, false) if limits.max_items > 0 => Some("generated_item_overflow"),
                        (false, true) if !model.frames.is_empty() => {
                            Some("generated_byte_overflow")
                        }
                        _ => None,
                    };
                }
                result.unwrap();
                model.frames.push_back((frame, payload_len));
            }
            Action::Pop => model.pop(&mut receiver),
            Action::Stop(reason) => {
                assert_stop(sender, receiver, reason);
                return Some(match reason {
                    FollowStop::Replaced => "generated_stop_replaced",
                    FollowStop::Lost => "generated_stop_lost",
                    FollowStop::NotAdmitted => "generated_stop_not_admitted",
                    FollowStop::Lag => panic!("lag must come from a rejected push"),
                });
            }
            Action::DropSender => {
                let had_backlog = !model.frames.is_empty();
                drop(sender);
                model.check(&bytes, limits);
                while !model.frames.is_empty() {
                    model.pop(&mut receiver);
                    model.check(&bytes, limits);
                }
                assert!(matches!(
                    receiver.recv().now_or_never(),
                    Some(FollowDelivery::Closed)
                ));
                model.check(&bytes, limits);
                return had_backlog.then_some("generated_drop_sender_drain");
            }
            Action::DropReceiver => {
                let had_backlog = !model.frames.is_empty();
                drop(receiver);
                assert_eq!(bytes.load(Ordering::Relaxed), 0);
                let size = case.draw(gs::integers::<usize>().max_value(max_payload));
                let result = sender.try_push(frame_output(size, case.draw(gs::booleans())));
                if limits.max_items == 0 || SLOT + size > limits.max_bytes {
                    assert_eq!(result, Err(FollowStop::Lag));
                } else {
                    assert_eq!(result, Ok(()));
                }
                assert_eq!(bytes.load(Ordering::Relaxed), 0);
                return had_backlog.then_some("generated_drop_receiver");
            }
        }
        model.check(&bytes, limits);
    }
    None
}

#[hegel::test(test_cases = 200)]
fn follow_backlog_matches_fifo_until_stopped(case: hegel::TestCase) {
    let limits = FollowQueueLimits {
        max_items: case.draw(gs::integers::<usize>().max_value(DEFAULT_FOLLOW_QUEUE_MAX_ITEMS)),
        max_bytes: case.draw(gs::integers::<usize>().max_value(DEFAULT_FOLLOW_QUEUE_MAX_BYTES)),
    };
    run_history(&case, limits, MAX_ROUTER_FRAME_BYTES);
}

#[test]
fn generated_small_queues_reach_both_caps_and_every_ending() {
    let required = [
        "generated_item_overflow",
        "generated_byte_overflow",
        "generated_stop_replaced",
        "generated_stop_lost",
        "generated_stop_not_admitted",
        "generated_drop_sender_drain",
        "generated_drop_receiver",
    ];
    run_seeded_campaign("follow_output_queue", &required, 200, |case, reach| {
        // Short queues make both caps reachable before a randomly placed terminal action.
        for _ in 0..8 {
            let limits = FollowQueueLimits {
                max_items: case.draw(gs::integers::<usize>().min_value(1).max_value(5)),
                max_bytes: case.draw(
                    gs::integers::<usize>()
                        .min_value(SLOT)
                        .max_value(5 * (SLOT + 512)),
                ),
            };
            if let Some(label) = run_history(case, limits, 1024) {
                reach.mark(label);
            }
        }
    });
}

#[test]
fn a_full_queue_releases_every_reservation_on_stop_or_receiver_drop() {
    let limits = FollowQueueLimits {
        max_items: 2,
        max_bytes: 2 * SLOT + 3,
    };
    for ending in [
        Some(FollowStop::Replaced),
        Some(FollowStop::Lost),
        Some(FollowStop::NotAdmitted),
        None,
    ] {
        let (sender, receiver) = follow_queue(limits);
        sender.try_push(frame_output(1, true)).unwrap();
        sender.try_push(frame_output(2, false)).unwrap();
        assert_eq!(
            sender.queued_bytes.load(Ordering::Relaxed),
            limits.max_bytes
        );
        if let Some(reason) = ending {
            assert_stop(sender, receiver, reason);
        } else {
            drop(receiver);
            assert_eq!(sender.queued_bytes.load(Ordering::Relaxed), 0);
        }
    }
}

#[test]
fn either_zero_budget_refuses_even_an_empty_frame() {
    for limits in [
        FollowQueueLimits {
            max_items: 0,
            max_bytes: usize::MAX,
        },
        FollowQueueLimits {
            max_items: 256,
            max_bytes: 0,
        },
    ] {
        let (sender, receiver) = follow_queue(limits);
        for saved in [false, true] {
            assert_eq!(
                sender.try_push(frame_output(0, saved)),
                Err(FollowStop::Lag)
            );
            assert_eq!(sender.queued_bytes.load(Ordering::Relaxed), 0);
        }
        assert_stop(sender, receiver, FollowStop::Lag);
    }
}

fn check_item_limit(limits: FollowQueueLimits) {
    let (sender, receiver) = follow_queue(limits);
    for count in 1..=limits.max_items {
        sender.try_push(frame_output(1, true)).unwrap();
        assert_eq!(
            sender.queued_bytes.load(Ordering::Relaxed),
            count * (SLOT + 1)
        );
    }
    assert_eq!(
        sender.try_push(frame_output(1, false)),
        Err(FollowStop::Lag)
    );
    assert_eq!(
        sender.queued_bytes.load(Ordering::Relaxed),
        limits.max_items * (SLOT + 1)
    );
    assert_stop(sender, receiver, FollowStop::Lag);
}

fn check_byte_limit(limits: FollowQueueLimits, first_payload: usize) {
    let (sender, receiver) = follow_queue(limits);
    let first_cost = SLOT + first_payload;
    let remaining_payload = limits.max_bytes - first_cost - SLOT;
    sender.try_push(frame_output(first_payload, true)).unwrap();
    assert_eq!(sender.queued_bytes.load(Ordering::Relaxed), first_cost);
    sender
        .try_push(frame_output(remaining_payload, false))
        .unwrap();
    assert_eq!(
        sender.queued_bytes.load(Ordering::Relaxed),
        limits.max_bytes
    );
    assert_eq!(
        sender.try_push(frame_output(1, false)),
        Err(FollowStop::Lag)
    );
    assert_eq!(
        sender.queued_bytes.load(Ordering::Relaxed),
        limits.max_bytes
    );
    assert_stop(sender, receiver, FollowStop::Lag);

    // A separate history exceeds the budget by exactly one payload byte.
    let (sender, receiver) = follow_queue(limits);
    sender.try_push(frame_output(first_payload, true)).unwrap();
    assert_eq!(
        sender.try_push(frame_output(remaining_payload + 1, false)),
        Err(FollowStop::Lag)
    );
    assert_eq!(sender.queued_bytes.load(Ordering::Relaxed), first_cost);
    assert_stop(sender, receiver, FollowStop::Lag);
}

#[test]
fn default_queue_accepts_exactly_256_items_or_768_kib() {
    let limits = FollowQueueLimits::default();
    assert_eq!(limits.max_items, 256);
    assert_eq!(limits.max_bytes, 768 * 1024);
    check_item_limit(limits);
    check_byte_limit(limits, MAX_ROUTER_FRAME_BYTES);
}

#[test]
fn tight_item_and_byte_limits_work_independently() {
    check_item_limit(FollowQueueLimits {
        max_items: 1,
        max_bytes: usize::MAX,
    });
    check_byte_limit(
        FollowQueueLimits {
            max_items: 65_536,
            max_bytes: SLOT * 2 + 7,
        },
        3,
    );
}
