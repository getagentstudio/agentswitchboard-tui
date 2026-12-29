use crate::{
    opencode_transport::tests::{open, send, setup_with_backend},
    session_settings::tests::driver,
};
use serde_json::{Value, json};
#[tokio::test]
async fn a_watched_turn_keeps_its_model_and_effort_on_every_read() {
    use crate::opencode_transport::tests::{event, get};
    use agentstudio_gateway_contract::observation_records::{
        Cursor, OrderedRecord, SessionObservation, TranscriptEvent,
    };
    use futures_util::{FutureExt, StreamExt};

    let mut backend = driver();
    let caps = backend.catalog.as_mut().unwrap();
    caps.current.effort = Some("high".into());
    caps.models[0].name = "Haiku 5.5".into();
    let (t, _) = setup_with_backend(backend);
    open(&t).await;
    let mut events = send(&t, "event", None).await;
    event(&mut events, "server.connected").await;
    let generation = t.lock().generation;
    let apply = |sequence, event| {
        let cursor = Cursor { epoch: 9, sequence };
        let record = OrderedRecord { sequence, event };
        t.apply_event(generation, SessionObservation::Live { cursor, record })
            .unwrap();
    };
    let started = TranscriptEvent::TurnStarted {
        turn_id: "watched".into(),
        input_id: "prompt".into(),
    };
    apply(1, started);
    {
        let mut screen = t.lock();
        let (_, caps) = screen.selection.current.as_mut().unwrap();
        caps.current.model = Some("b".into());
        caps.current.effort = Some("low".into());
        caps.models[0].id = "b".into();
        caps.models[0].name = "Other model".into();
    }
    for (sequence, turn) in [(2, "watched"), (3, "elsewhere")] {
        let item = json!({"id":format!("m{sequence}"),"order":sequence.to_string(),"firstSeenAtMs":43,"turn":turn,
            "body":{"kind":"assistant","group":{"id":turn,"order":sequence.to_string()},"body":{"kind":"message","text":{"text":"reply","cut":false}}}});
        apply(
            sequence,
            TranscriptEvent::SessionItem {
                item: serde_json::from_str(&item.to_string()).unwrap(),
            },
        );
    }
    let mut starts = vec![];
    while let Some(Some(bytes)) = events.body.next().now_or_never() {
        let bytes = bytes.unwrap();
        let frame: Value = serde_json::from_str(
            std::str::from_utf8(&bytes)
                .unwrap()
                .strip_prefix("data: ")
                .unwrap(),
        )
        .unwrap();
        if frame["type"] == "session.step.started" {
            starts.push(frame["data"]["model"].clone());
        }
    }
    let known = json!({"providerID":"claude","id":"a","variant":"high"});
    let unknown = crate::transcript_rows::unreported_model();
    assert_eq!(starts, [known.clone(), unknown.clone()]);
    // A new head request fetches the backend's empty page. Inspect the
    // live window before a new request, then read each answer by ID.
    let rows = t.lock().attachment.as_ref().unwrap().rows(|_, _| true);
    for (turn, model) in [("watched", known), ("elsewhere", unknown)] {
        let row = rows
            .iter()
            .find(|r| r["id"].as_str().unwrap().ends_with(turn))
            .unwrap();
        assert_eq!(row["model"], model);
        let path = format!("session/ses_demo/message/{}", row["id"].as_str().unwrap());
        assert_eq!(get(&t, &path).await["data"]["model"], model);
    }
    let models = get(&t, "model").await;
    let models = models["data"].as_array().unwrap();
    for name in ["Haiku 5.5", "Claude Code"] {
        let entry = models.iter().find(|model| model["name"] == name).unwrap();
        assert_eq!(entry["enabled"], false);
        assert_eq!(entry["status"], "deprecated");
    }
    assert_eq!(get(&t, "model/default").await["data"]["id"], "b");
}

#[tokio::test]
async fn only_an_answer_can_use_the_program_as_its_model_label() {
    use crate::opencode_transport::tests::get;
    use agentstudio_gateway_contract::session_commands_ext_wire::client::AgentProgram;
    for (agent, name) in [
        (AgentProgram::Claude, "Claude Code"),
        (AgentProgram::Codex, "Codex"),
        (AgentProgram::Antigravity, "Antigravity"),
        (AgentProgram::Cursor, "Cursor"),
    ] {
        let mut backend = driver();
        backend.catalog.as_mut().unwrap().agent_program = agent;
        let (transport, _) = setup_with_backend(backend);
        open(&transport).await;
        let models = get(&transport, "model").await;
        let all = models["data"].as_array().unwrap();
        let fallback = all.iter().find(|m| m["id"] == "unreported").unwrap();
        assert_eq!(fallback["name"], name);
        assert_eq!(fallback["status"], "deprecated");
        assert_eq!(fallback["enabled"], false);
        assert_eq!(get(&transport, "model/default").await["data"]["name"], "A");
        assert_eq!(
            get(&transport, "session/ses_demo").await["data"]["model"]["id"],
            "a"
        );
    }
}

#[test]
fn a_later_capabilities_read_cannot_fill_in_a_missing_turn_selection() {
    let mut labels = super::AnswerLabels::new("Claude");
    labels.observe_start("unreported", None);
    let backend = driver();
    labels.observe_start("unreported", backend.catalog.as_ref());
    assert_eq!(labels.models().count(), 0);
}

#[tokio::test]
async fn joined_setting_hints_correct_the_running_answer_and_leave_past_turns_alone() {
    use crate::opencode_transport::tests::get;
    use agentstudio_gateway_contract::observation_records::{
        Cursor, OrderedRecord, SessionObservation, TranscriptEvent, TurnActivity,
    };
    use std::sync::atomic::Ordering;
    let mut fixture = driver();
    let caps = fixture.catalog.as_mut().unwrap();
    let mut next = caps.models[0].clone();
    next.id = "b".into();
    next.name = "Haiku".into();
    caps.models.push(next);
    let (client, backend) = setup_with_backend(fixture);
    open(&client).await;
    let generation = client.lock().generation;
    let mut events = client.events.subscribe();
    let apply = |sequence, event| {
        client
            .apply_event(
                generation,
                SessionObservation::Live {
                    cursor: Cursor { epoch: 9, sequence },
                    record: OrderedRecord { sequence, event },
                },
            )
            .unwrap();
    };
    let start = |turn: &str| TranscriptEvent::TurnStarted {
        turn_id: turn.into(),
        input_id: format!("p-{turn}"),
    };
    let message = |order: u64, turn: &str| {
        let item = json!({"id":format!("m{order}"),"order":order.to_string(),"firstSeenAtMs":43,"turn":turn,
        "body":{"kind":"assistant","group":{"id":turn,"order":order.to_string()},"body":{"kind":"message","text":{"text":"reply","cut":false}}}});
        TranscriptEvent::SessionItem {
            item: serde_json::from_str(&item.to_string()).unwrap(),
        }
    };
    apply(1, start("first"));
    apply(2, message(2, "first"));
    apply(
        3,
        TranscriptEvent::TurnActivity {
            turn_id: "first".into(),
            activity: TurnActivity::Ended,
        },
    );
    apply(4, start("second"));
    apply(5, message(5, "second"));
    tokio::task::yield_now().await;
    let count = backend.catalog_reads.load(Ordering::SeqCst);
    let mut newer = backend.catalog.clone().unwrap();
    newer.current.model = Some("b".into());
    *backend.catalog_override.lock().unwrap() = Some(newer);
    for sequence in [6, 7] {
        let item = json!({"id":format!("option{sequence}"),"order":sequence.to_string(),"firstSeenAtMs":45,
            "body":{"kind":"session","body":{"kind":"settingChange","text":"default"}}});
        apply(
            sequence,
            TranscriptEvent::SessionItem {
                item: serde_json::from_str(&item.to_string()).unwrap(),
            },
        );
    }
    tokio::task::yield_now().await;
    assert_eq!(backend.catalog_reads.load(Ordering::SeqCst), count + 1);
    let mut starts = Vec::new();
    while let Ok(bytes) = events.try_recv() {
        let payload = std::str::from_utf8(&bytes)
            .unwrap()
            .trim()
            .strip_prefix("data: ")
            .unwrap();
        let frame: Value = serde_json::from_str(payload).unwrap();
        if frame["type"] == "session.step.started" {
            if frame["data"]["model"]["id"] == "b" {
                assert_eq!(frame["data"]["started"], 43);
            }
            starts.push(frame["data"]["model"]["id"].clone());
        }
        assert_ne!(frame["type"], "session.inbox.enqueued");
    }
    assert_eq!(starts, [json!("a"), json!("a"), json!("b")]);
    let rows = client.lock().attachment.as_ref().unwrap().rows(|_, _| true);
    for (turn, model) in [("first", "a"), ("second", "b")] {
        let row = rows
            .iter()
            .find(|row| row["id"].as_str().unwrap().ends_with(turn))
            .unwrap();
        assert_eq!(row["model"]["id"], model);
    }
    assert_eq!(
        get(&client, "session/ses_demo").await["data"]["model"]["id"],
        "b"
    );
    assert_eq!(get(&client, "model").await["data"][1]["name"], "Haiku");
    // OpenCode may still post the previous model while the refreshed catalog is in flight.
    let stale = json!({"model":{"providerID":"claude","id":"a"}});
    assert_eq!(
        send(&client, "session/ses_demo/model", Some(stale))
            .await
            .status,
        204
    );
    assert!(backend.tools.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_known_model_survives_detach_and_return_to_the_same_chat() {
    let (transport, _) = setup_with_backend(driver());
    open(&transport).await;
    {
        let mut screen = transport.lock();
        let caps = screen.selection.current.as_ref().unwrap().1.clone();
        screen
            .attachment
            .as_mut()
            .unwrap()
            .labels
            .observe_start("remember", Some(&caps));
    }
    transport.detach();
    open(&transport).await;
    let screen = transport.lock();
    let models = screen
        .attachment
        .as_ref()
        .unwrap()
        .labels
        .models()
        .map(|m| m.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(models, ["a"]);
}
