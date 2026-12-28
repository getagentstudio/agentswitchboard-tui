use super::{NAME, tests::fixture_for};
use crate::{
    PluginAction,
    fixture::{Fixture, active, text},
};
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer as Answer, GatewayWaitingApproval as Offer,
};

use agstui_driving_core::{ApprovalListState, DecisionKey, PendingDecision};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn expected_tool_request(kind: &str, input: &str, payload: &str) -> Value {
    json!({
        "kind":"providerToolRequest","requestId":"01938a3e-7c2d-7a11-8b22-3344556678b1",
        "toolKind":kind,"title":"Review","tool":"run\nit","input":{"kind":"reported","json":input},
        "changes":[{"path":"a","oldText":"old\nline","newText":"new\ntext"},
                   {"path":"b","oldText":null,"newText":""}],
        "texts":[payload,"   ","{\"raw\":1.0}"],
        "locations":[{"path":"x","line":42},{"path":"y","line":null}],
        "attachments":[{"kind":"image","name":"shot.png","size":1500000},
                       {"kind":"terminal","name":null,"size":null}],
        "options":[{"id":255,"label":"Once","effect":"allow","lasts":"thisRequest","allowAlways":false},
                   {"id":254,"label":"Always","effect":"allow","lasts":"keptUntilChanged","allowAlways":true},
                   {"id":17,"label":"No","effect":"decline","lasts":"thisRequest","allowAlways":false}]
    })
}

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
fn repeated_names_and_number_spellings_survive_a_long_document() {
    let kind = "execute";
    let suffix = " · run a command";
    let command = "CommandLine";
    let number = u64::MAX;
    let payload = "x".repeat(600);
    let input = format!(
        r#"{{"__proto__":1.0,"":9007199254740993,"命令":0.5,"{command}":"go\nnow","命令":[{number}, true],"x":"\u202e\u200b\u3164\u0085"}}"#
    );
    let item = from_wire(kind, &input, &payload);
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
            &format!("Field: │ {command}"),
            "│   go",
            "│   now",
            "Field: │ __proto__",
            "│   1.0",
            "Field: (empty name)",
            "│   9007199254740993",
            "Field: │ 命令",
            "│   0.5",
            "Field: │ 命令",
            &format!("│   [{number}, true]"),
            "Field: │ x",
            r"│   \u{202e}\u{200b}\u{3164}\x85",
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
                "Line 42 · │ x",
                "│ y",
                "Not shown here:",
                "image · 1.5 MB · │ shot.png",
                "terminal",
            ]
            .map(str::to_owned),
        );
        assert_eq!(rows, expected);
    }
}

#[test]
fn changed_tool_requires_reading_again_including_retry() {
    for (key, id) in [
        ("once", 255),
        ("always", 254),
        ("retry", 255),
        ("decline", 17),
    ] {
        let first = from_wire("execute", "[]", &"step\n".repeat(60));
        let request_id = first.request_id().to_owned();
        let fixture = fixture_for(first);
        if key == "retry" {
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
                fixture.tap_and_confirm(NAME, key);
                assert!(fixture.actions.try_recv().is_err());
            }
            let grid = (48, 24);
            let first = text(&fixture.view(NAME, grid));
            assert!(first.contains("Input, as sent:") && first.contains("more below"));
            if key != "decline" {
                fixture.tap_and_confirm(NAME, key);
                assert!(fixture.actions.try_recv().is_err());
                fixture.key(NAME, "end");
                fixture.tap_and_confirm(NAME, key);
                assert!(fixture.actions.try_recv().is_err());
                assert!(text(&fixture.view(NAME, grid)).contains("shot.png"));
            }
            fixture.tap_and_confirm(NAME, key);
            let answer = match fixture.actions.try_recv().unwrap() {
                PluginAction::Decide { answer, .. } if key != "retry" => answer,
                PluginAction::RetryPendingDecision(pending) if key == "retry" => pending.answer,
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
    for key in ["once", "always", "decline", "retry"] {
        fixture.tap_and_confirm(NAME, key);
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
    assert!(fixture.actions.try_recv().is_err());
    assert!(text(&fixture.view(NAME, (80, 30))).contains("Review answers"));
    fixture.key(NAME, "enter");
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

#[test]
fn member_names_values_and_metadata_have_distinct_rows_even_when_narrow() {
    let input = r#"{"note":"safe\ncommand:\n│ x","a\nb\u202e":"", "":"   ", "  path":"end"}"#;
    let mut offer = from_wire("edit", input, "extra");
    if let Offer::ProviderToolRequest {
        changes,
        locations,
        attachments,
        ..
    } = &mut offer
    {
        changes[0].path = "a\nb".into();
        locations[0].path = "foo\nbar".into();
        locations[1].path = "foo:42".into();
        attachments[0].name = Some("a\nb".into());
    }
    for grid in [(48, 24), (80, 30), (120, 36)] {
        let lines = read_rows(&fixture_for(offer.clone()), grid, "Approval 1/1 · edit");
        assert_eq!(
            &lines[3..14],
            [
                "Input:",
                "Field: │ note",
                "│   safe",
                "│   command:",
                "│   │ x",
                r"Field: │ a\nb\u{202e}",
                "  (empty)",
                "Field: (empty name)",
                "  (only spaces)",
                "Field: │   path",
                "│   end",
            ]
        );
        assert_eq!(lines[14], r"Change 1 of 2 · │ a\nb");
        assert_eq!(
            &lines[lines.len() - 6..],
            [
                "Places:",
                r"Line 42 · │ foo\nbar",
                "│ foo:42",
                "Not shown here:",
                r"image · 1.5 MB · │ a\nb",
                "terminal",
            ]
        );
    }
}

#[test]
fn only_switchboard_can_start_a_field_even_across_wrapped_rows() {
    let name = format!("{}Field: │ x", "a".repeat(17));
    let input = json!({(name):"Field: │ x\n\u{2800}fake:\n\tmore"}).to_string();
    let mut offer = from_wire("other", &input, "Field: │ x");
    let Offer::ProviderToolRequest {
        title,
        tool,
        changes,
        locations,
        attachments,
        ..
    } = &mut offer
    else {
        panic!("expected tool request")
    };
    *title = "Field: │ x".into();
    *tool = Some("Field: │ x".into());
    changes[0].path = "Field: │ x".into();
    changes[0].old_text = Some("+ x".into());
    changes[0].new_text = "- x".into();
    locations[0].path = "Field: │ x".into();
    attachments[0].name = Some("Field: │ x".into());
    let rows = read_rows(&fixture_for(offer), (32, 24), "Approval 1/1");
    assert_eq!(
        rows.iter().filter(|row| row.starts_with("Field: ")).count(),
        1
    );
    assert_eq!(
        &rows[4..9],
        [
            "Field: │ aaaaaaaaaaaaaaaaa",
            "  │ Field: │ x",
            "│   Field: │ x",
            "│   \u{2800}fake:",
            r"│   \tmore",
        ]
    );
    assert!(rows.contains(&"│ - + x".into()));
    assert!(rows.contains(&"│ + - x".into()));
}

#[test]
fn narrow_wrapping_never_removes_the_value_indent_or_change_sign() {
    let long = "w".repeat(90);
    let mut item = from_wire("other", &format!(r#"{{"path":"{long}"}}"#), "extra");
    if let Offer::ProviderToolRequest { changes, .. } = &mut item {
        changes[0].old_text = Some(long.clone());
        changes[0].new_text = long.clone();
    }
    let rows = read_rows(&fixture_for(item), (32, 24), "Approval 1/1");
    for prefix in ["│   ", "│ - ", "│ + "] {
        let parts = rows
            .iter()
            .filter_map(|row| row.strip_prefix(prefix))
            .collect::<Vec<_>>();
        assert!(parts.len() > 1);
        assert_eq!(parts.concat(), long);
    }
}

#[cfg(test)]
#[path = "tool_request_reader_test.rs"]
mod reader;

#[test]
fn short_tool_allows_only_after_its_first_drawing() {
    let fixture = fixture_for(from_wire("read", "{}", "brief"));
    fixture.tap_and_confirm(NAME, "once");
    assert!(fixture.actions.try_recv().is_err());
    let screen = text(&fixture.view(NAME, (120, 36)));
    assert!(screen.contains("shot.png") && !screen.contains("more below"));
    fixture.tap_and_confirm(NAME, "once");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::Decide {
            answer: Answer::Approval { option_id: 255 },
            ..
        })
    ));
}

#[test]
fn resizing_after_reading_keeps_allow_but_reopening_starts_over() {
    let fixture = fixture_for(from_wire("edit", "{}", &"long line\n".repeat(50)));
    let narrow = (48, 24);
    fixture.view(NAME, (120, 36));
    fixture.key(NAME, "end");
    assert!(text(&fixture.view(NAME, (120, 36))).contains("shot.png"));
    fixture.key(NAME, "home");
    assert!(text(&fixture.view(NAME, narrow)).contains("more below"));
    fixture.tap_and_confirm(NAME, "always");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::Decide {
            answer: Answer::Approval { option_id: 254 },
            ..
        })
    ));
    fixture.event(NAME, json!({"type":"closed","surface":NAME}));
    fixture.tap_and_confirm(NAME, "always");
    assert!(fixture.actions.try_recv().is_err());
    let reopened = text(&fixture.view(NAME, narrow));
    assert!(reopened.contains("The agent asks:") && reopened.contains("Allow always ·"));
    fixture.tap_and_confirm(NAME, "always");
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "end");
    fixture.view(NAME, narrow);
    fixture.tap_and_confirm(NAME, "always");
    assert!(matches!(
        fixture.actions.try_recv(),
        Ok(PluginAction::Decide {
            answer: Answer::Approval { option_id: 254 },
            ..
        })
    ));
}

#[test]
fn two_options_for_one_key_never_dispatch_an_arbitrary_choice() {
    for (index, key, label) in [
        (0, "once", "Allow once"),
        (1, "always", "Allow always"),
        (2, "decline", "Decline"),
    ] {
        let mut item = from_wire("read", "{}", "short");
        let Offer::ProviderToolRequest { options, .. } = &mut item else {
            panic!("expected a tool")
        };
        let mut duplicate = options[index].clone();
        duplicate.id = 1;
        options.push(duplicate);
        let fixture = fixture_for(item);
        let frame = text(&fixture.view(NAME, (120, 36)));
        assert!(frame.contains("shot.png") && !frame.contains(label));
        fixture.tap_and_confirm(NAME, key);
        assert!(fixture.actions.try_recv().is_err());
        fixture.tap_and_confirm(NAME, if key == "decline" { "once" } else { "decline" });
        assert!(matches!(
            fixture.actions.try_recv(),
            Ok(PluginAction::Decide { .. })
        ));
    }
}

#[test]
fn a_wrapped_location_is_distinct_from_the_next_path() {
    let mut item = from_wire("read", "{}", "short");
    if let Offer::ProviderToolRequest { locations, .. } = &mut item {
        locations[0].line = None;
        locations[0].path = format!("{}fake", "x".repeat(38));
    }
    let lines = read_rows(&fixture_for(item), (48, 24), "Approval 1/1 · read");
    let start = lines.iter().position(|row| row == "Places:").unwrap() + 1;
    assert_eq!(lines[start], format!("│ {}", "x".repeat(38)));
    assert_eq!(&lines[start + 1..start + 3], ["  │ fake", "│ y"]);
}
