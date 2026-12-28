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
