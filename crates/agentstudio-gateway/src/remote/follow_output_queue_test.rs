use super::*;
use agentstudio_link_wire::{EventNumber, RouterFrame};
use agentstudio_test_support::ReachTracker;
use futures_util::FutureExt;
use hegel::generators as gs;
use std::collections::VecDeque;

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

#[hegel::test(test_cases = 100)]
fn follow_backlog_matches_fifo_until_stopped(case: hegel::TestCase) {
    let mut reach = ReachTracker::new(&["items", "bytes", "replace", "lost", "refused", "drop"]);
    let actions = case.draw(gs::vecs(gs::integers::<u16>()));
    let slots = case.draw(gs::integers::<usize>().min_value(1).max_value(16));
    let size = case.draw(gs::integers::<usize>().min_value(1).max_value(4096));
    let cost = size_of::<GatewayOutput>() + size;
    let saved = case.draw(gs::booleans());
    for (label, reason) in [
        ("items", FollowStop::Lag),
        ("bytes", FollowStop::Lag),
        ("replace", FollowStop::Replaced),
        ("lost", FollowStop::Lost),
        ("refused", FollowStop::NotAdmitted),
        ("drop", FollowStop::Lost),
    ] {
        let limits = FollowQueueLimits {
            max_items: slots + usize::from(label == "bytes"),
            max_bytes: cost * (slots + usize::from(label != "bytes")),
        };
        let (sender, mut receiver) = follow_queue(limits);
        let bytes = sender.queued_bytes.clone();
        let mut model = VecDeque::new();
        for &action in &actions {
            if !model.is_empty() && (action % 3 == 0 || model.len() == slots) {
                let Some(FollowDelivery::Output(actual)) = receiver.recv().now_or_never() else {
                    panic!("a queued output must be ready");
                };
                assert_eq!(Some(actual), model.pop_front());
            } else {
                let output = frame_output(1 + usize::from(action) % size, action % 2 == 0);
                sender.try_push(output.clone()).unwrap();
                model.push_back(output);
            }
            assert!(bytes.load(Ordering::Relaxed) <= limits.max_bytes);
        }
        while let Some(expected) = model.pop_front() {
            let Some(FollowDelivery::Output(actual)) = receiver.recv().now_or_never() else {
                panic!("missing output");
            };
            assert_eq!(actual, expected);
        }
        assert_eq!(bytes.load(Ordering::Relaxed), 0);
        for count in 1..=slots {
            sender.try_push(frame_output(size, saved)).unwrap();
            assert_eq!(bytes.load(Ordering::Relaxed), count * cost);
        }
        if label == "drop" {
            drop(receiver);
        } else {
            if reason == FollowStop::Lag {
                assert_eq!(sender.try_push(frame_output(size, saved)), Err(reason));
                assert_eq!(bytes.load(Ordering::Relaxed), slots * cost);
            }
            sender.stop(reason);
            assert!(
                matches!(receiver.recv().now_or_never(), Some(FollowDelivery::Stopped(actual)) if actual == reason)
            );
        }
        assert_eq!(bytes.load(Ordering::Relaxed), 0);
        reach.mark(label);
    }
    reach.assert_all_reached();
}
