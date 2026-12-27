use super::{NAME, tests::fixture_for};
use crate::{
    PluginAction,
    fixture::{Fixture, active, text},
};
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer as Answer, GatewayWaitingApproval as Offer,
};
use agentstudio_test_support::tool_request_cases::{exercise_tool_requests, expected_tool_request};
use agstui_driving_core::{ApprovalListState, DecisionKey, PendingDecision};
use serde_json::json;
use std::collections::BTreeMap;

fn from_wire(kind: &str, input: &str, payload: &str) -> Offer {
    let expected: Offer =
        serde_json::from_value(expected_tool_request(kind, input, payload)).unwrap();
    let bytes = serde_json::to_vec(&expected).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn read_rows(fixture: &Fixture, grid: (u16, u16), heading: &str) -> Vec<String> {
    let mut rows = BTreeMap::new();
    loop {
        let frame = fixture.view(NAME, grid);
        assert_eq!(text(&frame.children()[0]), heading);
        let before = rows.len();
        for row in frame.children() {
            if let Some(id) = row.id().unwrap().strip_prefix("line-") {
                let n = id.parse::<usize>().unwrap();
                if let Some(previous) = rows.insert(n, text(row)) {
                    assert_eq!(previous, text(row));
                }
            }
        }
        assert!(rows.len() > before);
        if !text(&frame).contains("more below") {
            break;
        }
        fixture.key(NAME, "pagedown");
    }
    rows.into_values().collect()
}

#[test]
fn every_tool_kind_preserves_the_document_across_pages() {
    exercise_tool_requests(|kind, suffix, input, payload, number, command| {
        let item = from_wire(kind, input, payload);
        for grid in [(48, 24), (80, 30), (120, 36)] {
            let rows = read_rows(
                &fixture_for(item.clone()),
                grid,
                &format!("Approval 1/1{suffix}"),
            );
            let mut expected = vec![
                "The agent asks:",
                "│ Review",
                r"Tool: │ run\nit",
                "Input:",
                &format!("│ {command}"),
                "│ go",
                "│ now",
                "│ __proto__",
                "│ 1.0",
                "(empty)",
                "│ 9007199254740993",
                "│ 命令",
                "│ 0.5",
                "│ 命令",
                &format!("│ [{number}, true]"),
                "│ x",
                r"│ \u{202e}\u{200b}\u{3164}\x85",
                "Change 1 of 2 · │ a",
                "│ - old",
                "│ - line",
                "│ + new",
                "│ + text",
                "New file · │ b",
                "+ (empty)",
                "The agent adds (1 of 3):",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
            expected.extend(
                payload
                    .as_bytes()
                    .chunks(usize::from(grid.0) - 8)
                    .map(|part| format!("│ {}", std::str::from_utf8(part).unwrap())),
            );
            expected.extend(
                [
                    "The agent adds (2 of 3):",
                    "(only spaces)",
                    "The agent adds (3 of 3):",
                    r#"│ {"raw":1.0}"#,
                    "Places:",
                    "│ x:42",
                    "│ y",
                    "Not shown here:",
                    "│ image · shot.png · 1.5 MB",
                    "│ terminal",
                ]
                .map(str::to_owned),
            );
            assert_eq!(rows, expected);
        }
    });
}

#[test]
fn changed_tool_requires_reading_again_including_retry() {
    for (key, id) in [("a", 255), ("w", 254), ("r", 255), ("d", 17)] {
        let first = from_wire("execute", "[]", &"step\n".repeat(60));
        let request_id = first.request_id().to_owned();
        let fixture = fixture_for(first);
        if key == "r" {
            fixture
                .screen
                .lock()
                .unwrap()
                .active
                .as_mut()
                .unwrap()
                .pending
                .push(PendingDecision {
                    key: DecisionKey {
                        target: active().target,
                        request_id,
                    },
                    operation_id: "retry".into(),
                    answer: Answer::Approval { option_id: id },
                    attempt: 1,
                    in_flight: false,
                    last_error: None,
                });
        }
        for version in 0..2 {
            if version == 1 {
                fixture
                    .screen
                    .lock()
                    .unwrap()
                    .active
                    .as_mut()
                    .unwrap()
                    .approvals
                    .as_mut()
                    .unwrap()
                    .state = ApprovalListState::Ready {
                    generation: 1,
                    items: vec![from_wire("execute", "[1]", &"step\n".repeat(60))].into(),
                };
                fixture.key(NAME, key);
                assert!(fixture.actions.try_recv().is_err());
            }
            let grid = (48, 24);
            let first = text(&fixture.view(NAME, grid));
            assert!(first.contains("Input, as sent:") && first.contains("more below"));
            if key != "d" {
                fixture.key(NAME, key);
                assert!(fixture.actions.try_recv().is_err());
                fixture.key(NAME, "end");
                fixture.key(NAME, key);
                assert!(fixture.actions.try_recv().is_err());
                assert!(text(&fixture.view(NAME, grid)).contains("shot.png"));
            }
            fixture.key(NAME, key);
            let answer = match fixture.actions.try_recv().unwrap() {
                PluginAction::Decide { answer, .. } if key != "r" => answer,
                PluginAction::RetryPendingDecision(pending) if key == "r" => pending.answer,
                _ => panic!("wrong decision"),
            };
            assert_eq!(answer, Answer::Approval { option_id: id });
        }
    }
}

#[test]
fn unknown_request_has_no_decision_and_legacy_warning_is_exact() {
    let unknown = Offer::NotShown {
        request_id: "unknown".into(),
    };
    let fixture = fixture_for(unknown);
    let frame = text(&fixture.view(NAME, (120, 36)));
    assert!(frame.contains("This Mac's Switchboard is too old to show this request."));
    assert!(frame.contains("Update it, or answer on the web."));
    for key in ["a", "w", "d", "r", "enter"] {
        fixture.key(NAME, key);
        assert!(fixture.actions.try_recv().is_err());
    }
    for (field, len) in [("title", 200), ("subject", 500), ("description", 2000)] {
        for delta in [-1_i32, 0, 1] {
            let mut old =
                json!({"kind":"providerApproval","requestId":"old","title":"ok","options":[]});
            old[field] = json!(format!(
                "{}…",
                "é".repeat(usize::try_from(len + delta - 1).unwrap())
            ));
            let fixture = fixture_for(serde_json::from_value(old).unwrap());
            fixture.view(NAME, (80, 30));
            fixture.key(NAME, "end");
            assert_eq!(
                text(&fixture.view(NAME, (80, 30))).contains("Shortened by an older version."),
                delta == 0
            );
        }
    }
}

#[test]
fn oversized_question_stays_editable_with_the_previous_fields_intact() {
    let fixture = fixture_for(
        serde_json::from_value(json!({
            "kind":"providerQuestion","requestId":"q","prompt":"Names",
            "fields":[{"kind":"text","fieldId":254,"label":"First","required":true},
                      {"kind":"text","fieldId":255,"label":"Last","required":true}]
        }))
        .unwrap(),
    );
    fixture.view(NAME, (80, 30));
    let submit =
        |value: &str| fixture.event(NAME, json!({"type":"submit","node":"answer","text":value}));
    submit("keep");
    submit(&"\"".repeat(65536));
    assert!(fixture.actions.try_recv().is_err());
    // The retained draft is longer than a single visible input window.
    submit("corrected");
    let PluginAction::Decide { answer, .. } = fixture.actions.try_recv().unwrap() else {
        panic!("not sent")
    };
    let values = json!(answer);
    assert_eq!(values["answer"]["fields"][0]["value"]["value"], "keep");
    assert_eq!(values["answer"]["fields"][1]["value"]["value"], "corrected");
}

#[test]
fn five_thousand_changes_have_a_reachable_tail_and_rewrap_on_resize() {
    let mut item = from_wire("edit", "{}", "last");
    if let Offer::ProviderToolRequest { changes, .. } = &mut item {
        changes.resize(5000, changes[0].clone());
        changes.last_mut().unwrap().new_text = "last change".into();
    }
    let fixture = fixture_for(item);
    for grid in [(120, 36), (48, 24)] {
        fixture.view(NAME, grid);
        fixture.key(NAME, "end");
        assert!(text(&fixture.view(NAME, grid)).contains("last change"));
    }
}

#[test]
fn a_long_draft_and_the_size_error_remain_in_the_dialog() {
    use crate::{dialog_layout::Grid, question_fields::QuestionForm};
    use opencode_plugin_abi::Registered;
    let fields = serde_json::from_value::<Vec<_>>(json!([
        {"kind":"text","fieldId":255,"label":"Name","required":true}
    ]))
    .unwrap();
    let mut form = QuestionForm::default();
    let long = "x".repeat(128 * 1024);
    form.edit("answer", &long);
    assert!(form.answer(&fields).is_none());
    let mut host = Registered::new("test", None);
    let setup = host.setup();
    let grid = Grid {
        width: 74,
        rows: 27,
        read: setup.host(),
    };
    let mut footer = Vec::new();
    form.render(&fields, grid, &mut Vec::new(), &mut footer, true);
    assert!(footer.iter().any(|row| text(row) == long));
    assert!(
        footer
            .iter()
            .any(|row| text(row) == "This answer is too long. It can hold up to 128 KB.")
    );
}

#[test]
fn unreported_input_is_explicit_even_without_other_parts() {
    let item = serde_json::from_value(json!({
        "kind":"providerToolRequest","requestId":"r","title":"Inspect","toolKind":"other",
        "input":{"kind":"notReported"},"changes":[],"texts":[],"locations":[],"attachments":[],"options":[]
    })).unwrap();
    assert_eq!(
        read_rows(&fixture_for(item), (80, 30), "Approval 1/1"),
        [
            "The agent asks:",
            "│ Inspect",
            "The agent didn't say what the input is."
        ]
    );
}
