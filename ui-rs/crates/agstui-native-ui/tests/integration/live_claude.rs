//! The same shortened recording as the signed live-claude journey.
use crate::scripted_gateway::{ScriptedGateway, live_item, run_at_size};
use agentstudio_test_support::ManualLinkClock;
use serde_json::{Value, json};
use std::sync::Arc;

fn open_turn(id: &str) -> agentstudio_gateway_contract::observation_records::SessionObservation {
    use agentstudio_gateway_contract::observation_records::{
        Cursor, OrderedRecord, SessionObservation, TranscriptEvent,
    };
    SessionObservation::History {
        cursor: Cursor {
            epoch: 1,
            sequence: 0,
        },
        record: OrderedRecord {
            sequence: 0,
            event: TranscriptEvent::TurnBaseline {
                open_turn_id: Some(id.into()),
            },
        },
    }
}

const RECORDING: &str = include_str!("../../../../../scripts/verification/tui/live-claude.json");

// The echoed shell command contains both markers, but not on their own rows.
fn output_row(line: &str) -> &str {
    line.trim().trim_start_matches('┃').trim()
}

#[test]
fn bash_waits_then_shows_the_recorded_command_and_result() {
    let data: Value = serde_json::from_str(RECORDING).unwrap();
    let batches = data["liveScript"].as_array().unwrap();
    let turns = data["turns"].as_array().unwrap();
    let mut pending = &turns.last().unwrap()["item"];
    for (index, batch) in batches.iter().enumerate() {
        let command = ["ALLOWED-707", "STEP7_LINE_01", "sleep 15", "DECLINED-708"][index];
        let result = if index < 2 {
            "STEP7-ALLOW-OK"
        } else {
            "User refused permission"
        };
        for (width, height) in [(120, 36), (80, 30), (48, 24)] {
            let release = Arc::new(tokio::sync::Notify::new());
            let gateway = ScriptedGateway {
                capabilities: None,
                page: turns
                    .iter()
                    .take(turns.len() - 1)
                    .map(|turn| json!({"items":[turn["item"]]}))
                    .chain(std::iter::once(json!({"items":[pending]})))
                    .collect(),
                live: vec![
                    open_turn(pending["turn"].as_str().unwrap()),
                    live_item(1, &json!({"items":[batch[0]]})),
                    live_item(2, &json!({"items":[batch[1]]})),
                ]
                .into(),
                release: release.clone(),
            };
            let mut released = false;
            let screen = run_at_size(
                gateway,
                Arc::new(ManualLinkClock::new()),
                opentui::app::HeadlessOptions {
                    width,
                    height,
                    ..Default::default()
                },
                true,
                move |text| {
                    if !released && text.contains("Bash · Terminal") && !text.contains("Stopped") {
                        println!("{width} pending: {text}");
                        released = true;
                        release.notify_one();
                    }
                    released && text.contains(command) && text.contains(result)
                },
            );
            println!("{width} finished: {screen}");
            assert!(
                screen.contains(command) && screen.contains(result),
                "{screen}"
            );
            assert!(
                !screen.contains("```")
                    && !screen.contains("currentValue")
                    && !screen.contains("[{\""),
                "{screen}"
            );
            assert!(
                !screen.contains("Unsupported")
                    && !screen.contains("model not known")
                    && !screen.contains("no reason reported"),
                "{screen}"
            );
            if index < 2 {
                let first = if index == 0 {
                    "L01"
                } else {
                    "STEP7_LINE_01_VERIFICATION_PADDING_TEXT"
                };
                let rows = screen.lines().map(output_row).collect::<Vec<_>>();
                assert!(
                    rows.windows(2)
                        .any(|pair| pair == [first, "STEP7-ALLOW-OK"])
                        || rows.windows(3).any(|triple| triple[2] == "STEP7-ALLOW-OK"
                            && format!("{}{}", triple[0], triple[1]) == first),
                    "{screen}"
                );
            }
        }
        pending = batch.as_array().unwrap().last().unwrap();
    }
}

#[test]
fn a_call_first_seen_live_appears_once_and_replaces_its_spinner() {
    let data: Value = serde_json::from_str(RECORDING).unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    let gateway = ScriptedGateway {
        capabilities: None,
        page: data["turns"]
            .as_array()
            .unwrap()
            .iter()
            .take_while(|turn| turn["item"]["body"]["kind"] != "assistant")
            .map(|turn| json!({"items":[turn["item"]]}))
            .collect(),
        live: vec![
            open_turn("turn-0"),
            live_item(
                1,
                &json!({"items":[data["turns"].as_array().unwrap().last().unwrap()["item"]]}),
            ),
            live_item(2, &json!({"items":[data["liveScript"][0][0]]})),
            live_item(3, &json!({"items":[data["liveScript"][0][1]]})),
        ]
        .into(),
        release: release.clone(),
    };
    let mut released = false;
    let screen = run_at_size(
        gateway,
        Arc::new(ManualLinkClock::new()),
        Default::default(),
        true,
        move |frame| {
            if frame.contains("Run this exact") && !std::mem::replace(&mut released, true) {
                release.notify_one();
            }
            frame
                .lines()
                .any(|line| output_row(line) == "STEP7-ALLOW-OK")
        },
    );
    assert_eq!(screen.matches("ALLOWED-707").count(), 1, "{screen}");
    assert_eq!(
        screen
            .lines()
            .filter(|line| output_row(line) == "STEP7-ALLOW-OK")
            .count(),
        1,
        "{screen}"
    );
    assert!(!screen.contains("```"), "{screen}");
    assert!(!screen.contains("Bash · Terminal"), "{screen}");
}
