use crate::{
    SwitchboardTransport,
    opencode_transport::tests::{event, get, open, send, setup},
    route_backend::Backend,
};
use adapter_api::transport::Response;
use agentstudio_gateway_contract::observation_records::{
    Cursor, EndReason, OrderedRecord, SessionObservation, StopReason, TranscriptEvent,
    TurnActivity, TurnLostReason, TurnOutcome,
};
use futures_util::{FutureExt, StreamExt, stream};
use serde_json::{Value, json};
use std::sync::Arc;

type Feed = tokio::sync::mpsc::UnboundedSender<SessionObservation>;

fn live(sequence: u64, event: TranscriptEvent) -> SessionObservation {
    SessionObservation::Live {
        cursor: Cursor { epoch: 9, sequence },
        record: OrderedRecord { sequence, event },
    }
}

fn history(sequence: u64, event: TranscriptEvent) -> SessionObservation {
    SessionObservation::History {
        cursor: Cursor { epoch: 9, sequence },
        record: OrderedRecord { sequence, event },
    }
}

fn snapshot_end(sequence: u64) -> SessionObservation {
    SessionObservation::SnapshotEnd(Cursor { epoch: 9, sequence })
}

fn started(turn: &str) -> TranscriptEvent {
    TranscriptEvent::TurnStarted {
        turn_id: turn.into(),
        input_id: format!("{turn}-input"),
    }
}

fn ended(turn: &str, outcome: TurnOutcome) -> TranscriptEvent {
    TranscriptEvent::TurnEnded {
        turn_id: turn.into(),
        outcome,
    }
}

fn stopped(stop_reason: StopReason) -> TurnOutcome {
    TurnOutcome::Ended {
        stop_reason,
        local_cause: None,
    }
}

fn feed_into(backend: &Backend) -> Feed {
    let (feed, observations) = tokio::sync::mpsc::unbounded_channel();
    let observations = stream::unfold(observations, |mut queue| async move {
        queue
            .recv()
            .await
            .map(|observation| (Ok(observation), queue))
    });
    *backend.observation.lock().unwrap() = Some(observations.boxed());
    feed
}

/// Attaches `ses_demo` and opens the event stream, which starts following `feed`.
async fn attached() -> (SwitchboardTransport, Arc<Backend>, Feed, Response) {
    let (t, backend) = setup();
    let feed = feed_into(&backend);
    open(&t).await;
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    (t, backend, feed, events)
}

/// Every frame the stream has ready, decoded and checked against OpenCode's event types.
fn ready_kinds(events: &mut Response) -> Vec<(String, Value)> {
    let mut frames = Vec::new();
    while let Some(Some(chunk)) = events.body.next().now_or_never() {
        let bytes = chunk.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        let value: Value =
            serde_json::from_str(text.strip_prefix("data: ").unwrap().trim()).unwrap();
        let kind = value["type"].as_str().unwrap().to_owned();
        if !kind.starts_with("switchboard.") {
            let decoded = serde_json::from_value::<adapter_api::generated::V2Event>(value.clone());
            assert_eq!(decoded.unwrap().tag(), kind);
        }
        frames.push((kind, value));
    }
    frames
}

fn execution_frames(events: &mut Response) -> Vec<(String, Value)> {
    ready_kinds(events)
        .into_iter()
        .filter(|(kind, _)| kind.starts_with("session.execution.") || kind == "session.viewed")
        .collect()
}

async fn info(t: &SwitchboardTransport) -> Value {
    get(t, "session/ses_demo").await["data"].clone()
}

#[tokio::test]
async fn a_live_turn_reports_working_then_its_unread_result() {
    let (t, _, feed, mut events) = attached().await;
    feed.send(live(1, started("turn-a"))).unwrap();
    let frames = ready_kinds(&mut events);
    let kinds: Vec<_> = frames.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        ["switchboard.turn.changed", "session.execution.started"]
    );
    assert_eq!(frames[1].1["data"]["sessionID"], "ses_demo");
    assert_eq!(
        get(&t, "session/active").await,
        json!({"data":{"ses_demo":{"type":"busy"}}})
    );
    assert!(info(&t).await.get("outcome").is_none());

    feed.send(live(2, ended("turn-a", stopped(StopReason::EndTurn))))
        .unwrap();
    let frames = execution_frames(&mut events);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, "session.execution.succeeded");
    let session = info(&t).await;
    assert_eq!(session["outcome"], "succeeded");
    assert!(session["time"]["idle"].as_u64().unwrap() > 0);
    assert!(session["time"].get("viewed").is_none());
    assert_eq!(get(&t, "session/active").await, json!({"data":{}}));
}

#[tokio::test]
async fn each_turn_end_maps_to_the_outcome_opencode_shows() {
    let lost = |reason| TurnOutcome::Lost { reason };
    let cases = [
        (Some(stopped(StopReason::MaxTokens)), "succeeded", None),
        (None, "succeeded", None),
        (Some(stopped(StopReason::Cancelled)), "interrupted", None),
        (
            Some(stopped(StopReason::Refusal)),
            "failed",
            Some("The provider refused the turn"),
        ),
        (
            Some(lost(TurnLostReason::ProviderTurnFailed)),
            "failed",
            Some("The provider reported the turn failed"),
        ),
    ];
    for (outcome, expected, message) in cases {
        let (t, _, feed, mut events) = attached().await;
        feed.send(live(1, started("turn-a"))).unwrap();
        let end = match &outcome {
            Some(outcome) => ended("turn-a", outcome.clone()),
            None => TranscriptEvent::TurnActivity {
                turn_id: "turn-a".into(),
                activity: TurnActivity::Ended,
            },
        };
        feed.send(live(2, end)).unwrap();
        let frames = execution_frames(&mut events);
        let kinds: Vec<_> = frames.iter().map(|(kind, _)| kind.as_str()).collect();
        let finished = format!("session.execution.{expected}");
        assert_eq!(kinds, ["session.execution.started", finished.as_str()]);
        if let Some(message) = message {
            assert_eq!(frames[1].1["data"]["error"]["message"], message);
        }
        if expected == "interrupted" {
            assert_eq!(frames[1].1["data"]["reason"], "user");
        }
        assert_eq!(info(&t).await["outcome"], expected, "{outcome:?}");
    }
}

#[tokio::test]
async fn replayed_history_never_reports_an_old_result() {
    let (t, _, feed, mut events) = attached().await;
    feed.send(history(1, started("turn-a"))).unwrap();
    feed.send(history(2, ended("turn-a", stopped(StopReason::Refusal))))
        .unwrap();
    feed.send(snapshot_end(2)).unwrap();
    assert_eq!(execution_frames(&mut events), []);
    assert!(info(&t).await.get("outcome").is_none());
    // A session already running when attached is working, not finished.
    feed.send(live(3, started("turn-b"))).unwrap();
    assert_eq!(
        execution_frames(&mut events)[0].0,
        "session.execution.started"
    );
}

#[tokio::test]
async fn attaching_mid_turn_reports_working_and_a_missed_end_reports_how_it_ended() {
    let (t, backend, feed, mut events) = attached().await;
    feed.send(history(1, started("turn-a"))).unwrap();
    feed.send(snapshot_end(1)).unwrap();
    assert_eq!(
        execution_frames(&mut events)[0].0,
        "session.execution.started"
    );

    // Detached while running: the next replay shows the turn failed while unobserved.
    t.detach();
    let feed = {
        drop(feed);
        feed_into(&backend)
    };
    assert!(t.open_session("ses_demo").await);
    get(&t, "session/ses_demo/message").await;
    feed.send(history(1, started("turn-a"))).unwrap();
    let lost = TurnOutcome::Lost {
        reason: TurnLostReason::EndNotObservable,
    };
    feed.send(history(2, ended("turn-a", lost))).unwrap();
    feed.send(snapshot_end(2)).unwrap();
    let frames = execution_frames(&mut events);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, "session.execution.failed");
    assert_eq!(info(&t).await["outcome"], "failed");
}

#[tokio::test]
async fn a_lost_link_does_not_decide_the_outcome_of_a_turn() {
    let (t, _, feed, mut events) = attached().await;
    feed.send(SessionObservation::Ended(EndReason::Lost))
        .unwrap();
    assert_eq!(execution_frames(&mut events), []);
    assert!(info(&t).await.get("outcome").is_none());

    let (t, _, feed, mut events) = attached().await;
    feed.send(live(1, started("turn-a"))).unwrap();
    feed.send(SessionObservation::Ended(EndReason::Lost))
        .unwrap();
    let frames = execution_frames(&mut events);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, "session.execution.started");
    assert!(info(&t).await.get("outcome").is_none());
    assert_eq!(get(&t, "session/active").await, json!({"data":{}}));
}

#[tokio::test]
async fn viewing_acknowledges_only_the_reported_result() {
    let (t, _, feed, mut events) = attached().await;
    let view = |idle: Value| {
        let t = t.clone();
        async move {
            send(&t, "session/ses_demo/view", Some(json!({"idle":idle})))
                .await
                .status
        }
    };
    // Nothing has ended yet: nothing to acknowledge.
    assert_eq!(view(json!(5)).await, 204);
    assert_eq!(execution_frames(&mut events), []);

    feed.send(live(1, started("turn-a"))).unwrap();
    feed.send(live(2, ended("turn-a", stopped(StopReason::EndTurn))))
        .unwrap();
    execution_frames(&mut events);
    let idle = info(&t).await["time"]["idle"].as_u64().unwrap();
    assert_eq!(view(json!(idle - 1)).await, 204);
    assert_eq!(execution_frames(&mut events), []);
    assert_eq!(view(json!(idle)).await, 204);
    let frames = execution_frames(&mut events);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].0, "session.viewed");
    assert_eq!(frames[0].1["data"]["idle"], idle);
    assert_eq!(info(&t).await["time"]["viewed"], idle);
    // The same watermark again is already acknowledged.
    assert_eq!(view(json!(idle)).await, 204);
    assert_eq!(execution_frames(&mut events), []);
    for invalid in [json!("soon"), json!(-1)] {
        assert_eq!(view(invalid).await, 400);
    }

    // On a clock that has not moved, the next result is still newer than the view.
    feed.send(live(3, started("turn-b"))).unwrap();
    feed.send(live(4, ended("turn-b", stopped(StopReason::EndTurn))))
        .unwrap();
    execution_frames(&mut events);
    let next = info(&t).await;
    assert!(next["time"]["idle"].as_u64().unwrap() > idle);
    assert_eq!(next["time"]["viewed"], idle);
}

#[tokio::test]
async fn a_turn_started_elsewhere_refreshes_the_composer_once() {
    use std::sync::atomic::Ordering;
    let (t, backend, feed, mut events) = attached().await;
    let first = backend.catalog_reads.load(Ordering::SeqCst);
    *backend.catalog_override.lock().unwrap()=Some(serde_json::from_value(json!({
        "agentProgram":"claude","state":"loaded","workingDirectory":"/demo",
        "current":{"mode":"plan","model":"sonnet","effort":"high"},
        "models":[{"id":"sonnet","name":"Sonnet 4","efforts":["high"]}],
        "modes":[{"id":"plan","name":"Plan"}],"skills":[],"commands":[],
        "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
        "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}
    })).unwrap());
    feed.send(live(1, started("remote"))).unwrap();
    feed.send(live(2, TranscriptEvent::ReceiptStep)).unwrap();
    let _ = ready_kinds(&mut events);
    tokio::task::yield_now().await;
    assert_eq!(backend.catalog_reads.load(Ordering::SeqCst), first + 1);
    let frames = ready_kinds(&mut events);
    assert!(!frames.iter().any(|(kind, _)| matches!(
        kind.as_str(),
        "session.agent.selected" | "session.model.selected"
    )));
    let updated = t.take_reported_info("ses_demo").unwrap();
    assert_eq!(updated.agent.unwrap().as_str(), "Claude · Plan");
    let current = info(&t).await;
    assert_eq!(current["model"]["id"], "sonnet");
    assert_eq!(current["model"]["variant"], "high");
    assert!(backend.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn only_an_observed_end_settles_a_turn_after_link_loss() {
    for resumed in [true, false] {
        let (t, backend, feed, mut events) = attached().await;
        feed.send(live(1, started("watched"))).unwrap();
        feed.send(SessionObservation::Ended(EndReason::Lost))
            .unwrap();
        assert_eq!(execution_frames(&mut events).len(), 1);
        let resumed_feed = feed_into(&backend);
        resumed_feed
            .send(history(
                1,
                TranscriptEvent::TurnBaseline {
                    open_turn_id: resumed.then(|| "watched".into()),
                },
            ))
            .unwrap();
        resumed_feed.send(snapshot_end(1)).unwrap();
        let target = t.lock().focused.clone().unwrap();
        assert!(t.retry_lost(&target));
        let restored = execution_frames(&mut events);
        assert_eq!(t.with_projection(|p| p.turn_unresolved()), Some(false));
        assert_eq!(restored.len(), usize::from(resumed));
        assert!(info(&t).await.get("outcome").is_none());
        if !resumed {
            assert_eq!(
                t.with_projection(|p| p.running_turn_id().is_none()),
                Some(true)
            );
            continue;
        }
        resumed_feed
            .send(live(
                2,
                TranscriptEvent::TurnActivity {
                    turn_id: "watched".into(),
                    activity: TurnActivity::Ended,
                },
            ))
            .unwrap();
        assert_eq!(
            execution_frames(&mut events)[0].0,
            "session.execution.succeeded"
        );
        assert_eq!(t.with_projection(|p| p.turn_unresolved()), Some(false));
    }
}

#[tokio::test]
async fn a_replayed_end_after_the_idle_baseline_supplies_the_real_outcome() {
    let (t, backend, feed, mut events) = attached().await;
    feed.send(live(1, started("watched"))).unwrap();
    feed.send(SessionObservation::Ended(EndReason::Lost))
        .unwrap();
    assert_eq!(execution_frames(&mut events).len(), 1);
    let resumed = feed_into(&backend);
    resumed
        .send(history(
            1,
            TranscriptEvent::TurnBaseline { open_turn_id: None },
        ))
        .unwrap();
    resumed
        .send(history(2, ended("watched", stopped(StopReason::Cancelled))))
        .unwrap();
    resumed.send(snapshot_end(2)).unwrap();
    let target = t.lock().focused.clone().unwrap();
    assert!(t.retry_lost(&target));
    assert_eq!(
        execution_frames(&mut events)[0].0,
        "session.execution.interrupted"
    );
    assert_eq!(info(&t).await["outcome"], "interrupted");
}

#[tokio::test]
async fn empty_and_recovered_choices_do_not_announce_a_switch() {
    let (t, _, _, mut events) = attached().await;
    let target = t.lock().focused.clone().unwrap();
    let full = crate::session_settings::tests::driver().catalog.unwrap();
    let mut cold = full.clone();
    cold.models.clear();
    cold.modes.clear();
    cold.current.model = Some("default".into());
    cold.current.mode = Some("default".into());
    let publish = |caps| {
        t.install_choices(&mut t.lock(), &target, caps, false);
    };
    let mut empty = cold.clone();
    empty.current.mode = Some("auto".into());
    for value in [
        full.clone(),
        cold,
        full.clone(),
        empty,
        full.clone(),
        full.clone(),
    ] {
        publish(value);
        let frames = ready_kinds(&mut events);
        assert!(
            !frames.iter().any(|(kind, _)| matches!(
                kind.as_str(),
                "session.agent.selected" | "session.model.selected"
            )),
            "{frames:?}"
        );
    }
    let mut next = full;
    next.current.mode = Some("plan".into());
    let mut model = next.models[0].clone();
    model.id = "b".into();
    model.name = "Second".into();
    next.models.push(model);
    next.current.model = Some("b".into());
    publish(next);
    let frames = ready_kinds(&mut events);
    for kind in ["session.agent.selected", "session.model.selected"] {
        assert_eq!(
            frames.iter().filter(|(name, _)| name == kind).count(),
            1,
            "{frames:?}"
        );
    }
}

#[tokio::test]
async fn a_second_turn_does_not_report_the_old_turn_outcome_as_its_own() {
    let (t, _, feed, mut events) = attached().await;
    feed.send(live(1, started("one"))).unwrap();
    feed.send(live(2, ended("one", stopped(StopReason::Refusal))))
        .unwrap();
    assert_eq!(execution_frames(&mut events).len(), 2);
    assert_eq!(info(&t).await["outcome"], "failed");
    feed.send(live(3, started("two"))).unwrap();
    assert_eq!(execution_frames(&mut events).len(), 1);
    assert!(info(&t).await.get("outcome").is_none());
}

#[tokio::test]
async fn an_empty_report_shows_the_last_known_mode_and_model_without_offering_stale_choices() {
    let (t, _, _, mut events) = attached().await;
    let target = t.lock().focused.clone().unwrap();
    let full = crate::session_settings::tests::driver().catalog.unwrap();
    let mut cold = full.clone();
    cold.models.clear();
    cold.modes.clear();
    cold.current.mode = Some("default".into());
    cold.current.model = Some("default".into());
    t.install_choices(&mut t.lock(), &target, full.clone(), false);
    t.install_choices(&mut t.lock(), &target, cold, false);
    let notice = t.recovery_notice().unwrap_or_default();
    assert!(
        notice.contains("Last known") && notice.contains("Code") && notice.contains("A"),
        "{notice}"
    );
    let models = get(&t, "model").await;
    let agents = get(&t, "agent").await;
    assert!(models.to_string().contains(&notice), "{models}");
    assert!(!agents.to_string().contains("Current mode"), "{agents}");
    assert!(
        t.lock()
            .selection
            .current
            .as_ref()
            .unwrap()
            .1
            .modes
            .is_empty()
    );
    t.install_choices(&mut t.lock(), &target, full, false);
    assert!(
        !t.recovery_notice()
            .unwrap_or_default()
            .contains("Last known")
    );
    assert!(execution_frames(&mut events).is_empty());
}

#[tokio::test]
async fn a_failed_turn_has_a_reason_in_place_of_ready() {
    let (t, _, feed, mut events) = attached().await;
    feed.send(live(1, started("turn"))).unwrap();
    feed.send(live(
        2,
        ended(
            "turn",
            TurnOutcome::Lost {
                reason: TurnLostReason::ProviderTurnFailed,
            },
        ),
    ))
    .unwrap();
    assert_eq!(execution_frames(&mut events).len(), 2);
    assert_eq!(
        t.recovery_notice().as_deref(),
        Some("The provider reported the turn failed")
    );
}

#[tokio::test]
async fn confirmed_close_without_turn_end_clears_busy_and_wakes_the_store() {
    use crate::{opencode_route_table::ActionRoute, opencode_transport::tests::setup_with_backend};
    use agentstudio_gateway_contract::session_command_wire::SessionCommandOutcome;
    use opencode_store::SessionStatus;
    use std::sync::atomic::{AtomicBool, Ordering};

    for (kind, ending, route) in [
        ("closeSession", "closed", ActionRoute::Close),
        ("archiveSession", "archived", ActionRoute::Archive),
    ] {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (transport, backend) = setup_with_backend(Backend {
                    expected_action: Some(kind),
                    command_reply: Some((
                        SessionCommandOutcome::OnRecord { receipt: 3 },
                        Some(json!({"kind":"answered","ending":{"kind":ending}})),
                    )),
                    ..Default::default()
                });
                let transport = Arc::new(transport);
                let feed = feed_into(&backend);
                open(&transport).await;
                let bridge = crate::ProjectionStoreBridge::local(transport.clone()).unwrap();
                let data = bridge.data();
                let mut events = send(&transport, "event", None).await;
                event(&mut events, "server.connected").await;
                feed.send(live(1, started("running"))).unwrap();
                let frames = execution_frames(&mut events);
                assert_eq!(frames[0].0, "session.execution.started");
                data.apply([serde_json::from_value::<adapter_api::generated::V2Event>(
                    frames[0].1.clone(),
                )
                .unwrap()]);
                let status = || data.read(|state| state.status("ses_demo"));
                assert_eq!(status(), SessionStatus::Running);
                assert_eq!(
                    get(&transport, "session/active").await["data"]["ses_demo"]["type"],
                    "busy"
                );

                let notified = Arc::new(AtomicBool::new(false));
                let observed = notified.clone();
                let target = transport.lock().focused.clone().unwrap();
                let weak = Arc::downgrade(&transport);
                transport.set_on_change(Arc::new(move || {
                    if weak.upgrade().is_some_and(|source| {
                        source.chat_closed("ses_demo") || source.chat_archived(&target)
                    }) {
                        observed.store(true, Ordering::SeqCst);
                    }
                }));
                let reply = transport.session_action("ses_demo", route, b"{}").await;
                drop(feed);
                assert_eq!(reply.unwrap_or_else(|e| e).status, 200);
                assert!(notified.load(Ordering::SeqCst));
                assert_eq!(transport.chat_closed("ses_demo"), kind == "closeSession");
                assert_eq!(get(&transport, "session/active").await, json!({"data":{}}));
                assert!(transport.clear_lost_activity(data));
                assert_eq!(status(), SessionStatus::Idle);
                assert!(!transport.clear_lost_activity(data));
                assert!(transport.read_chat(|_, _, _, _, chat, _| !chat.unwrap().running()));
                assert!(execution_frames(&mut events).is_empty());
                assert!(info(&transport).await.get("outcome").is_none());
            })
            .await;
    }
}
