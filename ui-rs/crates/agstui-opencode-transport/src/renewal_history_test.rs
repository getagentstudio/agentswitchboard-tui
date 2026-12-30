use super::*;
use crate::opencode_transport::tests::{open, send, setup};
use agentstudio_test_support::{ManualLinkClock, ReachTracker, campaign_settings};
use futures_util::poll;
use hegel::{Hegel, generators as draw};
use std::sync::{Arc, atomic::Ordering::SeqCst};

const BRANCHES: [&str; 5] = ["idle", "renew", "refuse", "feed loss", "prompt"];
const DENIED: &str = "This chat can't be read right now. Trying again.";

#[test]
fn generated_renewal_histories_recover_or_explain_enter() {
    let mut reach = ReachTracker::new(&BRANCHES);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| {
        let actions = (0..case.draw(draw::integers::<usize>().min_value(1).max_value(12)))
            .map(|_| case.draw(draw::integers::<usize>().max_value(3)))
            .collect::<Vec<_>>();
        runtime.block_on(exercise(&actions, &mut reach));
    })
    .settings(campaign_settings("renewal", 100))
    .run();
    reach.assert_all_reached();
}

async fn exercise(actions: &[usize], reach: &mut ReachTracker) {
    let (mut client, peer) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    client.clock = clock.clone();
    open(&client).await;
    let mut updates = client.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(client.follow_sessions(updates));
    let mut delay = 1;
    let mut denied = false;
    for (index, &action) in actions.iter().enumerate() {
        let reason = match action {
            0 => EndReason::Completed,
            1 => EndReason::Stop,
            2 => EndReason::NotAdmitted,
            _ => EndReason::Lost,
        };
        let pages = peer.page_calls.load(SeqCst);
        let snapshot = Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        });
        let events = if action == 2 {
            vec![]
        } else {
            vec![Ok(snapshot)]
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        *peer.observation.lock().unwrap() = Some(
            stream::iter(events)
                .chain(stream::once(
                    async move { Ok(Event::Ended(rx.await.unwrap())) },
                ))
                .boxed(),
        );
        if index > 0 {
            clock.advance(Duration::from_millis(delay * 1000 - 1));
            assert!(poll!(&mut task).is_pending());
            assert!(peer.observation.lock().unwrap().is_some());
            clock.advance(Duration::from_millis(1));
            delay = (delay * 2).min(30);
        }
        assert!(poll!(&mut task).is_pending());
        assert!(peer.observation.lock().unwrap().is_none());
        if action == 0 {
            clock.advance(Duration::from_secs(40));
            delay = 1;
        }
        if action != 2 {
            assert!(client.connection().live());
            denied = false;
        }
        // This history exercises the backoff path when a renewal probe fails.
        peer.fail_dial.store(action == 1, SeqCst);
        tx.send(reason).unwrap();
        assert!(poll!(&mut task).is_pending());
        peer.fail_dial.store(false, SeqCst);
        if action == 2 {
            denied = true;
            assert_eq!(peer.page_calls.load(SeqCst), pages);
        }
        assert_eq!(client.send_block("ses_demo"), denied.then_some(DENIED));
        reach.mark(BRANCHES[action]);
    }
    if !denied {
        *peer.observation.lock().unwrap() = Some(
            stream::iter([Ok(Event::SnapshotEnd(Cursor {
                epoch: 10,
                sequence: 1,
            }))])
            .chain(stream::pending())
            .boxed(),
        );
        clock.advance(Duration::from_secs(delay));
        assert!(poll!(&mut task).is_pending());
        assert!(client.connection().live());
        assert!(peer.observation.lock().unwrap().is_none());
    }
    let _response = send(
        &client,
        "session/ses_demo/prompt",
        Some(json!({"text":"once"})),
    )
    .await;
    assert_eq!(peer.commands.lock().unwrap().len(), usize::from(!denied));
    assert_eq!(client.send_block("ses_demo"), denied.then_some(DENIED));
    reach.mark("prompt");
}
