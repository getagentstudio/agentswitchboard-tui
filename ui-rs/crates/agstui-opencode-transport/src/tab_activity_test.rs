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
    b.activity_answers
        .lock()
        .unwrap()
        .push_back(Some(vec![Activity::Idle; 8]));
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
    let names = [
        "run",
        "wait",
        "finish",
        "idle",
        "unknown",
        "view",
        "elsewhere",
        "leave elsewhere",
    ];
    let mut reach = ReachTracker::new(&names);
    let mut counts = [0usize; 8];
    Hegel::new(|case| {
        let mut marks = [TabMark::Unknown; 3];
        let mut model = ["state not known"; 3];
        for _ in 0..32 {
            let index = case.draw(draw::integers::<usize>().max_value(2));
            let action = case.draw(draw::integers::<usize>().max_value(5));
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
                3 => (4, "state not known"),
                4 => (5, "state not known"),
                _ => (6, "not followed here"),
            };
            model[index] = label;
            if marks[index] == TabMark::Elsewhere && action < 4 {
                reach.mark(names[7]);
                counts[7] += 1;
            }
            marks[index] = if action == 5 {
                TabMark::Elsewhere
            } else if action == 4 {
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
    source
        .lock()
        .connection
        .lose(1, agstui_driving_core::LossCause::Relay);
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
    source.lock().connection = Default::default();
    source.watch_tabs(&ids, Some(ids[0].clone()));
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(backend.samples.lock().unwrap().len(), 2);
    assert_eq!(
        source.background_marks().values().next(),
        Some(&TabMark::Running)
    );
}

#[tokio::test]
async fn two_stalled_leaders_cannot_starve_the_next_two_tabs() {
    let (source, b, clock) = screen(4).await;
    let ids = (1..=4).map(|n| format!("ses_{n}")).collect::<Vec<_>>();
    source.watch_tabs(&ids, None);
    b.block_activity.store(true, Ordering::SeqCst);
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    assert!(poll!(&mut worker).is_pending());
    b.block_activity.store(false, Ordering::SeqCst);
    b.activity_answers.lock().unwrap().push_back(Some(vec![
        running(1),
        running(0),
        Activity::Unknown,
        Activity::Unknown,
    ]));
    clock.advance(Duration::from_secs(5));
    assert!(poll!(&mut worker).is_pending());
    let calls = b.samples.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[1]
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["ses_3", "ses_4", "ses_1", "ses_2"]
    );
    let marks = source.background_marks();
    assert_eq!(marks[&calls[0][2]], TabMark::Waiting);
    assert_eq!(marks[&calls[0][3]], TabMark::Running);
}
#[tokio::test]
async fn unsupported_clears_marks_outside_the_failed_batch() {
    let (source, b, clock) = screen(10).await;
    let ids = (1..=10).map(|n| format!("ses_{n}")).collect::<Vec<_>>();
    source.watch_tabs(&ids, None);
    b.activity_answers
        .lock()
        .unwrap()
        .extend([Some(vec![running(2); 8]), None]);
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(
        source
            .background_marks()
            .values()
            .filter(|m| **m == TabMark::Waiting)
            .count(),
        8
    );
    clock.advance(Duration::from_secs(4));
    assert!(poll!(&mut worker).is_pending());
    let marks = source.background_marks();
    assert_eq!(marks.len(), 10);
    assert!(marks.values().all(|mark| *mark == TabMark::Unknown));
}
#[tokio::test]
async fn home_alias_resolves_before_tracking_a_departing_turn() {
    let (source, b, _clock) = screen(1).await;
    let (target, _) = source.listed("ses_demo").unwrap();
    source.lock().selection.alias = Some(("alias".into(), target.clone()));
    source
        .lock()
        .chats
        .entry(target.clone())
        .or_default()
        .start("one");
    let ids = ["alias".into(), "ses_1".into()];
    source.watch_tabs(&ids, Some("alias".into()));
    source.watch_tabs(&ids, Some("ses_1".into()));
    b.activity_answers
        .lock()
        .unwrap()
        .push_back(Some(vec![Activity::Idle]));
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(source.background_marks()[&target], TabMark::Done);
}
#[tokio::test]
async fn remote_attachment_loss_does_not_pause_local_sampling() {
    let remote = serde_json::from_value(
        serde_json::json!({"sessionId":"ses_far","machineId":"other","title":"Far",
    "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000002","endpointId":"codex-other"}}),
    )
    .unwrap();
    let (source, b) = setup_with_backend(Backend {
        listed_elsewhere: vec![remote],
        ..Default::default()
    });
    assert!(source.refresh_sessions().await);
    assert!(source.open_session("ses_far").await);
    crate::opencode_transport::tests::get(&source, "session/ses_far/message").await;
    source.lock().selection.machines = Some(vec![ListedMachine {
        machine_id: "m".into(),
        this_mac: true,
        label: None,
        endpoints: vec![],
        reachable: true,
    }]);
    source
        .lock()
        .connection
        .lose(3, agstui_driving_core::LossCause::Link);
    source.watch_tabs(
        &["ses_demo".into(), "ses_far".into()],
        Some("ses_far".into()),
    );
    b.activity_answers
        .lock()
        .unwrap()
        .push_back(Some(vec![running(1)]));
    let worker = source.follow_tab_activity();
    tokio::pin!(worker);
    assert!(poll!(&mut worker).is_pending());
    assert_eq!(
        source.background_marks().values().next(),
        Some(&TabMark::Waiting)
    );
}

#[tokio::test]
async fn picker_limits_two_hundred_active_sessions_to_one_requested_batch() {
    use agstui_driving_core::SessionListViewState;
    let sessions = (0..200)
        .map(|i| {
            serde_json::json!({
                "title":"Remote","sessionId":format!("ses_{i}"), "machineId":if i==0 {"local"} else {"remote-mac"},"sessionState":"active",
                "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000002","endpointId":"codex-local"}
            })
        })
        .collect::<Vec<_>>();
    let (source, backend) = setup_with_backend(Backend {
        directory: Some(serde_json::from_value(serde_json::json!({
            "sessions":sessions, "machines":[{"machineId":"local","thisMac":true,"reachable":true,"endpoints":[]},{"machineId":"remote-mac","thisMac":false,"reachable":false,"endpoints":[]}]
        })).unwrap()),
        ..Default::default()
    });
    assert!(source.refresh_sessions().await);
    let generation = match source.lock().core.session_list() {
        SessionListViewState::Loaded { generation, .. } => *generation,
        _ => panic!("directory did not load"),
    };
    backend
        .activity_answers
        .lock()
        .unwrap()
        .extend([None, Some(vec![running(0)])]);
    let targets = (0..200)
        .map(|i| source.listed(&format!("ses_{i}")).unwrap().0)
        .collect::<Vec<_>>();
    let mut wrong_endpoint = targets[0].clone();
    wrong_endpoint.endpoint.service_id = "wrong".into();
    let mut requested = vec![wrong_endpoint, targets[199].clone(), targets[199].clone()];
    requested.extend(targets.clone());
    assert!(
        source
            .picker_activity(generation + 1, requested.clone())
            .await
            .is_empty()
    );
    assert!(source.picker_activity(generation, vec![]).await.is_empty());
    assert!(backend.samples.lock().unwrap().is_empty());
    let marks = source.picker_activity(generation, requested).await;
    {
        let calls = backend.samples.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].len(), MAX_ACTIVITY_TARGETS);
        assert_eq!(calls[0][0], targets[199]);
        assert_eq!(calls[0][1..], targets[..MAX_ACTIVITY_TARGETS - 1]);
        assert_eq!(marks.len(), MAX_ACTIVITY_TARGETS);
        assert!(calls[0].iter().all(|id| marks[id] == TabMark::Unknown));
    }
    let remote = targets[150].clone();
    let marks = source
        .picker_activity(generation, vec![remote.clone()])
        .await;
    assert_eq!(marks[&remote], TabMark::Running);
    assert_eq!(backend.samples.lock().unwrap()[1], [remote]);
}

#[tokio::test]
async fn picker_accepts_partial_activity_after_the_gateway_deadline_and_stops_at_seven_seconds() {
    use agstui_driving_core::SessionListViewState;
    let (mut source,backend)=setup_with_backend(Backend{
        directory:Some(serde_json::from_value(serde_json::json!({"sessions":[
            {"sessionId":"a","title":"First","machineId":"one","sessionState":"active","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}},
            {"sessionId":"b","title":"Second","machineId":"two","sessionState":"active","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000002","endpointId":"claude-local"}}
        ]})).unwrap()),
        ..Default::default()
    });
    let clock = Arc::new(ManualLinkClock::new());
    source.clock = clock.clone();
    assert!(source.refresh_sessions().await);
    let generation = match source.lock().core.session_list() {
        SessionListViewState::Loaded { generation, .. } => *generation,
        _ => panic!("missing directory"),
    };
    backend.block_activity.store(true, Ordering::SeqCst);
    backend
        .activity_answers
        .lock()
        .unwrap()
        .push_back(Some(vec![running(0), Activity::Unknown]));
    let requested = vec![source.listed("a").unwrap().0, source.listed("b").unwrap().0];
    let read = source.picker_activity(generation, requested.clone());
    tokio::pin!(read);
    assert!(poll!(&mut read).is_pending());
    clock.advance(Duration::from_millis(5100));
    assert!(poll!(&mut read).is_pending());
    backend.release_activity.notify_one();
    let marks = read.await;
    assert_eq!(marks.len(), 2);
    assert_eq!(
        marks[&backend.samples.lock().unwrap()[0][0]],
        TabMark::Running
    );
    assert_eq!(
        marks[&backend.samples.lock().unwrap()[0][1]],
        TabMark::Unknown
    );
    let stalled = source.picker_activity(generation, requested);
    tokio::pin!(stalled);
    assert!(poll!(&mut stalled).is_pending());
    clock.advance(Duration::from_secs(7));
    assert!(poll!(&mut stalled).is_ready());
}
