use super::*;
use crate::{
    opencode_transport::tests::{open, send, setup_with_backend},
    route_backend::Backend,
};
use agentstudio_gateway_contract::{
    session_command_wire::SessionCommandOutcome, session_list_wire::ListedMachine,
};
use agentstudio_test_support::{ManualLinkClock, ReachTracker, campaign_settings};
use futures_util::poll;
use hegel::{Hegel, generators as draw};
use std::sync::atomic::Ordering;
fn running(waiting: u8) -> Activity {
    Activity::Running {
        turn_id: "one".into(),
        waiting: Some(waiting),
    }
}
async fn screen(count: usize) -> (SwitchboardTransport, Arc<Backend>, Arc<ManualLinkClock>) {
    let (mut transport, backend) = setup_with_backend(Backend {
        extra_sessions: count,
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    assert!(transport.refresh_sessions().await);
    transport.lock().selection.machines = Some(vec![ListedMachine {
        machine_id: "m".into(),
        label: None,
        reachable: true,
        this_mac: true,
        endpoints: vec![],
    }]);
    (transport, backend, clock)
}
#[tokio::test]
async fn open_tabs_only_one_batch_at_a_time_with_wait_completion_loss_and_old_gateway() {
    let (source, backend, clock) = screen(2).await;
    let ids = ["ses_demo".into(), "ses_1".into(), "ses_2".into()];
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    source.watch_tabs(&ids[..1], Some(ids[0].clone()));
    assert!(poll!(&mut worker).is_pending());
    assert!(backend.samples.lock().unwrap().is_empty());
    backend.activity_answers.lock().unwrap().extend([
        Some(vec![running(0), running(1)]),
        Some(vec![Activity::Idle, running(0)]),
        Some(vec![Activity::Unknown, running(2)]),
        None,
    ]);
    source.watch_tabs(&ids, Some(ids[0].clone()));
    let mark = |id: &str| {
        source
            .background_marks()
            .into_iter()
            .find(|(target, _)| target.session_id == id)
            .unwrap()
            .1
    };
    assert_eq!(mark("ses_1"), TabMark::Unknown);
    backend.block_activity.store(true, Ordering::SeqCst);
    assert!(poll!(&mut worker).is_pending());
    clock.advance(Duration::from_secs(4));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(backend.samples.lock().unwrap().len(), 1);
    backend.block_activity.store(false, Ordering::SeqCst);
    backend.release_activity.notify_one();
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(
        (mark("ses_1"), mark("ses_2")),
        (TabMark::Done, TabMark::Running)
    );
    clock.advance(Duration::from_secs(4));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(
        (mark("ses_1"), mark("ses_2")),
        (TabMark::Unknown, TabMark::Waiting)
    );
    clock.advance(Duration::from_secs(4));
    assert!(poll!(&mut worker).is_pending());
    clock.advance(Duration::from_secs(40));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(backend.samples.lock().unwrap().len(), 4);
    assert!(
        source
            .background_marks()
            .values()
            .all(|mark| *mark == TabMark::Unknown)
    );
}
#[tokio::test]
async fn activity_rotation_finds_the_ninth_tab_and_never_queries_a_remote_mac() {
    let (source, b, clock) = screen(10).await;
    let ids = (1..=10).map(|n| format!("ses_{n}")).collect::<Vec<_>>();
    source.watch_tabs(&ids, None);
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    assert!(poll!(&mut worker).is_pending());
    clock.advance(Duration::from_secs(4));
    assert!(poll!(&mut worker).is_pending());
    {
        let calls = b.samples.lock().unwrap();
        assert_eq!(calls[0].len(), 8);
        assert_eq!(calls[1][0].session_id, "ses_9");
    }
    source.lock().selection.machines = None;
    source.watch_tabs(&ids, None);
    clock.advance(Duration::from_secs(8));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(b.samples.lock().unwrap().len(), 2);
    assert!(
        source
            .background_marks()
            .values()
            .all(|m| *m == TabMark::Elsewhere)
    );
}
#[tokio::test]
async fn status_worker_keeps_eight_newest_and_never_restarts_old_prompts() {
    let (mut source, backend) = setup_with_backend(Backend {
        command_reply: Some((SessionCommandOutcome::UnknownCommand, None)),
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    source.clock = clock.clone();
    open(&source).await;
    for i in 0..10 {
        assert_eq!(
            send(
                &source,
                "session/ses_demo/prompt",
                Some(serde_json::json!({"text":format!("draft {i}")}))
            )
            .await
            .status,
            409
        );
    }
    tokio::task::yield_now().await;
    clock.advance(Duration::from_secs(1));
    tokio::task::yield_now().await;
    let ids = backend
        .commands
        .lock()
        .unwrap()
        .iter()
        .rev()
        .take(8)
        .map(|c| c.request["requestId"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(backend.status_calls.lock().unwrap().as_slice(), ids);
    clock.advance(Duration::from_secs(601));
    source.start_status_worker(true);
    tokio::task::yield_now().await;
    assert_eq!(backend.status_calls.lock().unwrap().len(), 8);
}
#[test]
fn three_chat_histories_match_the_last_sample_and_seen_completion() {
    let names = ["run", "wait", "finish", "idle", "unknown", "view"];
    let mut reach = ReachTracker::new(&names);
    let mut counts = [0usize; 6];
    Hegel::new(|case| {
        let mut marks = [TabMark::Unknown; 3];
        let mut model = ["?"; 3];
        for _ in 0..32 {
            let index = case.draw(draw::integers::<usize>().max_value(2));
            let action = case.draw(draw::integers::<usize>().max_value(4));
            let answer = match action {
                0 => running(0),
                1 => running(1),
                2 => Activity::Idle,
                _ => Activity::Unknown,
            };
            let (kind, label) = match action {
                0 => (0, "running"),
                1 => (1, "needs you"),
                2 if matches!(model[index], "running" | "needs you" | "done") => (2, "done"),
                2 => (3, ""),
                3 => (4, "?"),
                _ => (5, "?"),
            };
            model[index] = label;
            marks[index] = if action == 4 {
                TabMark::Unknown
            } else {
                marks[index].after(answer)
            };
            assert_eq!(marks.map(TabMark::label), model);
            reach.mark(names[kind]);
            counts[kind] += 1;
        }
    })
    .settings(campaign_settings("three open chats", 500))
    .run();
    reach.assert_all_reached();
    assert!(counts.iter().all(|n| *n >= 10), "{counts:?}");
}

#[tokio::test]
async fn activity_disconnect_invalidates_a_late_sample_and_reconnect_wakes_once() {
    let (source, backend, clock) = screen(1).await;
    let ids = ["ses_demo".into(), "ses_1".into()];
    source.watch_tabs(&ids, Some(ids[0].clone()));
    backend
        .activity_answers
        .lock()
        .unwrap()
        .extend([Some(vec![running(1)]), Some(vec![running(0)])]);
    backend.block_activity.store(true, Ordering::SeqCst);
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    assert!(poll!(&mut worker).is_pending());
    source.lock().relay_lost = Some(1);
    source.watch_tabs(&ids, Some(ids[0].clone()));
    backend.block_activity.store(false, Ordering::SeqCst);
    backend.release_activity.notify_one();
    assert!(poll!(&mut worker).is_pending());
    clock.advance(Duration::from_secs(10));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(backend.samples.lock().unwrap().len(), 1);
    assert_eq!(
        source.background_marks().values().next(),
        Some(&TabMark::Unknown)
    );
    source.lock().relay_lost = None;
    source.watch_tabs(&ids, Some(ids[0].clone()));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(backend.samples.lock().unwrap().len(), 2);
    assert_eq!(
        source.background_marks().values().next(),
        Some(&TabMark::Running)
    );
}
