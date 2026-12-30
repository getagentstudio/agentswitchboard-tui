//! N2: OpenCode's own footer times a live answer from its prompt. A prompt saved with
//! `firstSeenAtMs: 0`, after a turn saved in 2023, must never make it a multi-day duration.
use crate::scripted_gateway::item;
use crate::scripted_gateway::{ScriptedGateway, answer, live, live_item, prompt, run_headless};
use agentstudio_gateway_contract::observation_records::{StopReason, TranscriptEvent, TurnOutcome};
use agentstudio_test_support::ManualLinkClock;
use serde_json::json;
use std::{sync::Arc, time::Duration};

/// When the attachment opens: a real 2026 clock reading.
const OPENED_MS: u64 = 1_798_000_000_000;
const NOV_2023_MS: u64 = 1_700_000_000_001;

#[test]
fn a_live_answer_is_timed_from_its_saved_prompt() {
    check_footer(None, "Claude · Claude Code · 7.0s");
}

#[test]
fn only_the_watched_answer_names_the_model_at_its_start() {
    let caps = serde_json::from_value(json!({
        "agentProgram":"claude","state":"loaded","workingDirectory":"/demo",
        "current":{"model":"haiku","effort":"default"},
        "models":[{"id":"haiku","name":"Haiku 5.5","efforts":["default","low"]}],
        "modes":[],"skills":[],"commands":[],
        "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
        "can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},
               "findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}
    }))
    .unwrap();
    check_footer(Some(Ok(caps)), "Claude · Haiku 5.5 · 7.0s");
}

fn check_footer(
    capabilities: Option<agstui_driving_core::CapabilitiesResult>,
    expected: &'static str,
) {
    let clock = Arc::new(ManualLinkClock::new());
    clock.advance(Duration::from_millis(OPENED_MS));
    let release = Arc::new(tokio::sync::Notify::new());
    let ended = TurnOutcome::Ended {
        stop_reason: StopReason::EndTurn,
        local_cause: None,
    };
    let started = TranscriptEvent::TurnStarted {
        turn_id: "t".into(),
        input_id: "m4".into(),
    };
    let mut reply = answer(5, OPENED_MS + 7_000, "new answer");
    reply["items"][0]["turn"] = "t".into();
    let gateway = ScriptedGateway {
        capabilities,
        page: vec![
            prompt(1, NOV_2023_MS, "old question"),
            answer(2, NOV_2023_MS + 4_000, "old answer"),
            item(3, NOV_2023_MS + 5_000, json!({"kind":"session","body":{"kind":"other","sourceKind":"usage","text":"not JSON"}})),
            // Saved before the Router recorded first-seen times.
            prompt(4, 0, "new question"),
        ],
        live: vec![
            live(1, started),
            live_item(2, &reply),
            live_item(3,&item(6, OPENED_MS+8_000, json!({"kind":"session","body":{"kind":"other","sourceKind":"usage","text":r#"{"used":26345,"size":1000000}"#}}))),
            live(
                4,
                TranscriptEvent::TurnEnded {
                    turn_id: "t".into(),
                    outcome: ended,
                },
            ),
        ]
        .into(),
        release: release.clone(),
    };
    let stepped = clock.clone();
    let mut released = false;
    let screen = run_headless(gateway, clock, move |text| {
        // The answer arrives 7s after the saved prompt showed.
        if text.contains("new question") && !std::mem::replace(&mut released, true) {
            stepped.advance(Duration::from_secs(7));
            release.notify_one();
        }
        text.contains("new answer") && text.contains(expected)
    });
    // The unreported prompt time shows when the attachment opened, so the answer took 7s.
    assert!(
        screen.lines().any(|line| line.contains(expected)),
        "{screen}"
    );
    assert!(
        !screen.contains("switchboard/") && !screen.contains("Gateway"),
        "{screen}"
    );
    assert!(
        !screen.contains("model not known")
            && !screen.contains("Unsupported")
            && !screen.contains("26345"),
        "{screen}"
    );
    println!("footer cells: {screen}");
    let days = screen.as_bytes().windows(3);
    let mut days = days.filter(|w| w[0].is_ascii_digit() && w[1] == b'd' && w[2] == b' ');
    assert!(days.next().is_none(), "multi-day duration: {screen}");
}

#[test]
fn native_footer_only_shows_reported_tokens() {
    for measured in [false, true] {
        let mut reply = answer(2, NOV_2023_MS + 500, "Metering example");
        reply["items"][0]["turn"] = "metered".into();
        let mut page = vec![prompt(1, NOV_2023_MS, "Question"), reply];
        if measured {
            let mut reading = item(
                3,
                NOV_2023_MS + 501,
                json!({"kind":"session","body":{"kind":"usage","reading":{"scope":"turn","metric":{"kind":"inputTokens"},"amount":{"kind":"count","value":"937"}}}}),
            );
            reading["items"][0]["turn"] = "metered".into();
            page.push(reading);
        }
        let gateway = ScriptedGateway {
            capabilities: None,
            page,
            live: Default::default(),
            release: Default::default(),
        };
        let screen = run_headless(gateway, Arc::new(ManualLinkClock::new()), move |text| {
            text.contains("Metering example") && (!measured || text.contains("937"))
        });
        assert!(screen.contains("Metering example"), "{screen}");
        assert_eq!(screen.contains("937"), measured, "{screen}");
        assert!(
            !screen.contains("0 (0%)") && !screen.contains("$0.00"),
            "{screen}"
        );
    }
}
