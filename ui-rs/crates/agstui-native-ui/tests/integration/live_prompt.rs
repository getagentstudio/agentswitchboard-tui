//! A prompt that reaches the session while it starts running stays on screen. OSC 7501's
//! `working` must not hide the prompt that started the turn.
use crate::scripted_gateway::{ScriptedGateway, answer, live, live_item, prompt, run_headless};
use agentstudio_gateway_contract::observation_records::{TranscriptEvent, TurnActivity};
use agentstudio_test_support::ManualLinkClock;
use std::sync::Arc;

#[test]
fn a_delivered_prompt_stays_visible_while_its_turn_runs() {
    let release = Arc::new(tokio::sync::Notify::new());
    let running = TranscriptEvent::TurnActivity {
        turn_id: "turn-live".into(),
        activity: TurnActivity::Running,
    };
    let gateway = ScriptedGateway {
        capabilities: None,
        page: vec![
            prompt(1, 10, "saved question"),
            answer(2, 20, "saved answer"),
        ],
        // The order the gateway fixture uses: the saved prompt, then the running turn.
        live: vec![
            live_item(1, &prompt(3, 30, "live prompt roundtrip")),
            live(2, running),
        ]
        .into(),
        release: release.clone(),
    };
    let mut released = false;
    let mut running_seen = false;
    let screen = run_headless(gateway, Arc::new(ManualLinkClock::new()), move |text| {
        if text.contains("saved answer") && !std::mem::replace(&mut released, true) {
            release.notify_one();
        }
        running_seen |= text.contains("esc interrupt");
        running_seen && text.contains("live prompt roundtrip")
    });
    assert!(screen.contains("esc interrupt"), "turn never ran: {screen}");
    assert!(screen.contains("live prompt roundtrip"), "{screen}");
}
