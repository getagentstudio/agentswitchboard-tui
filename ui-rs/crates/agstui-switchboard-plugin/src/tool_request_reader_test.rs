//! Read the visible document without the renderer, JSON parser, or field positions.
use super::{fixture_for, read_rows};
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval as Offer;
use agentstudio_test_support::tool_request_cases::{
    DrawnInput, ToolRequestCase, exercise_tool_requests,
};
use std::{iter::Peekable, vec::IntoIter};

type Rows = Peekable<IntoIter<String>>;

fn escaped(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' => r"\n".into(),
            '\t' => r"\t".into(),
            '\x1b' | '\r' | '\u{85}' => format!(r"\x{:02x}", u32::from(ch)),
            '\u{202e}' | '\u{200b}' | '\u{3164}' => format!(r"\u{{{:x}}}", u32::from(ch)),
            _ => ch.to_string(),
        })
        .collect()
}

// The 17 Unicode space separators, listed independently of the renderer.
const SPACE_SEPARATORS: &str = " \u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\
    \u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{202f}\u{205f}\u{3000}";

fn blank(text: &str) -> Option<&'static str> {
    if text.is_empty() {
        Some("(empty)")
    } else if text.chars().all(|ch| SPACE_SEPARATORS.contains(ch)) {
        Some("(only spaces)")
    } else {
        None
    }
}

fn take(rows: &mut Rows, prefix: &str) -> String {
    let row = rows.next().expect("missing line");
    row.strip_prefix(prefix)
        .unwrap_or_else(|| panic!("expected {prefix:?} in {row:?}"))
        .into()
}

fn single_line(rows: &mut Rows, prefix: &str) -> String {
    let mut text = take(rows, prefix);
    while rows.peek().is_some_and(|line| line.starts_with("  │ ")) {
        text.push_str(&take(rows, "  │ "));
    }
    text
}

fn assert_named(rows: &mut Rows, label: &str, text: &str) {
    if let Some(empty) = blank(text) {
        if !label.is_empty() {
            assert_eq!(rows.next().unwrap(), label);
        }
        assert_eq!(rows.next().unwrap(), empty);
    } else {
        let prefix = if label.is_empty() {
            "│ ".to_owned()
        } else {
            format!("{label} │ ")
        };
        assert_eq!(single_line(rows, &prefix), escaped(text));
    }
}

// Each original line starts a row. Only a soft wrap may divide its characters.
fn assert_content(mut pieces: impl Iterator<Item = String>, text: &str) {
    for paragraph in text.split('\n') {
        let expected = escaped(paragraph);
        let mut observed = pieces.next().expect("missing paragraph");
        while observed.len() < expected.len() {
            observed.push_str(&pieces.next().expect("lost wrapped characters"));
        }
        assert_eq!(observed, expected);
    }
    assert_eq!(pieces.next(), None);
}

fn assert_block(rows: &mut Rows, sign: &str, text: &str) {
    if let Some(empty) = blank(text) {
        assert_eq!(rows.next().unwrap(), format!("{sign}{empty}"));
        return;
    }
    let prefix = format!("│ {sign}");
    let pieces = std::iter::from_fn(|| {
        if rows.peek()?.starts_with(&prefix) {
            Some(take(rows, &prefix))
        } else {
            None
        }
    });
    assert_content(pieces, text);
}

#[derive(Debug, PartialEq)]
enum FieldText {
    Placeholder(String),
    Agent(Vec<String>),
}

// Only a label before the bar starts a member, regardless of the text behind it.
fn read_members(rows: &mut Rows) -> Vec<(FieldText, FieldText)> {
    let mut fields = vec![];
    while let Some(name) = rows.peek().and_then(|row| row.strip_prefix("Field: ")) {
        let name = match name {
            "(empty name)" | "(only spaces)" => FieldText::Placeholder(take(rows, "Field: ")),
            _ => FieldText::Agent(vec![single_line(rows, "Field: │ ")]),
        };
        let value = if rows.peek().is_some_and(|row| row.starts_with("  (")) {
            FieldText::Placeholder(take(rows, "  "))
        } else {
            let mut parts = vec![];
            while rows.peek().is_some_and(|row| row.starts_with("│   ")) {
                parts.push(take(rows, "│   "));
            }
            assert!(!parts.is_empty(), "missing value");
            FieldText::Agent(parts)
        };
        fields.push((name, value));
    }
    fields
}

fn assert_input(rows: &mut Rows, input: &DrawnInput) {
    match input {
        DrawnInput::NotReported => assert_eq!(
            rows.next().unwrap(),
            "The agent didn't say what the input is."
        ),
        DrawnInput::AsSent(raw) => {
            assert_eq!(rows.next().unwrap(), "Input, as sent:");
            assert_block(rows, "", raw);
        }
        DrawnInput::Members(members) => {
            if members.is_empty() {
                return;
            }
            assert_eq!(rows.next().unwrap(), "Input:");
            let actual = read_members(rows);
            let mut expected = members.iter().collect::<Vec<_>>();
            expected.sort_by_key(|(key, _)| key != "command" && key != "CommandLine");
            assert_eq!(actual.len(), expected.len());
            for ((name, value), (key, text)) in actual.into_iter().zip(expected) {
                let key_text = match blank(key) {
                    Some("(empty)") => FieldText::Placeholder("(empty name)".into()),
                    Some(spaces) => FieldText::Placeholder(spaces.into()),
                    None => FieldText::Agent(vec![escaped(key)]),
                };
                assert_eq!(name, key_text);
                match (value, blank(text)) {
                    (FieldText::Placeholder(own), Some(expected)) => assert_eq!(own, expected),
                    (FieldText::Agent(parts), None) => assert_content(parts.into_iter(), text),
                    other => panic!("wrong value attribution: {other:?}"),
                }
            }
        }
    }
}

fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let (units, label) = if bytes < 1_000_000 {
        (1000u128, "KB")
    } else {
        (1_000_000, "MB")
    };
    let rounded = (u128::from(bytes) + units / 20) / (units / 10);
    format!("{}.{} {label}", rounded / 10, rounded % 10)
}

fn assert_document(rows: &mut Rows, case: &ToolRequestCase) {
    let source = &case.central_offer;
    assert_eq!(rows.next().unwrap(), "The agent asks:");
    assert_block(rows, "", source["title"].as_str().unwrap());
    if let Some(tool) = source["tool"].as_str() {
        assert_named(rows, "Tool:", tool);
    }
    assert_input(rows, &case.input);
    let changes = source["changes"].as_array().unwrap();
    for (index, change) in changes.iter().enumerate() {
        let path = change["path"].as_str().unwrap();
        if let Some(old) = change["oldText"].as_str() {
            assert_named(
                rows,
                &format!("Change {} of {} ·", index + 1, changes.len()),
                path,
            );
            assert_block(rows, "- ", old);
        } else {
            assert_named(rows, "New file ·", path);
        }
        assert_block(rows, "+ ", change["newText"].as_str().unwrap());
    }
    let texts = source["texts"].as_array().unwrap();
    for (index, text) in texts.iter().enumerate() {
        let expected = if texts.len() == 1 {
            "The agent adds:".to_owned()
        } else {
            format!("The agent adds ({} of {}):", index + 1, texts.len())
        };
        assert_eq!(rows.next().unwrap(), expected);
        assert_block(rows, "", text.as_str().unwrap());
    }
    let places = source["locations"].as_array().unwrap();
    if !places.is_empty() {
        assert_eq!(rows.next().unwrap(), "Places:");
    }
    for place in places {
        let label = place["line"]
            .as_u64()
            .map(|n| format!("Line {n} ·"))
            .unwrap_or_default();
        assert_named(rows, &label, place["path"].as_str().unwrap());
    }
    let attachments = source["attachments"].as_array().unwrap();
    if !attachments.is_empty() {
        assert_eq!(rows.next().unwrap(), "Not shown here:");
    }
    for file in attachments {
        let mut label = file["kind"].as_str().unwrap().to_owned();
        if let Some(bytes) = file["size"].as_u64() {
            label.push_str(&format!(" · {}", size(bytes)));
        }
        if let Some(name) = file["name"].as_str() {
            assert_named(rows, &format!("{label} ·"), name);
        } else {
            assert_eq!(rows.next().unwrap(), label);
        }
    }
    assert_eq!(rows.next(), None);
}

#[test]
fn every_tool_kind_preserves_the_document_across_pages() {
    exercise_tool_requests(|case| {
        let expected: Offer = serde_json::from_value(case.wire.clone()).unwrap();
        let encoded = serde_json::to_vec(&expected).unwrap();
        for grid in [(48, 24), (80, 30), (120, 36)] {
            let fixture = fixture_for(serde_json::from_slice(&encoded).unwrap());
            let heading = format!("Approval 1/1{}", case.heading_suffix);
            let rows = read_rows(&fixture, grid, &heading);
            assert_document(&mut rows.into_iter().peekable(), &case);
        }
    });
}

#[test]
fn unicode_space_separators_are_named_in_every_tool_field() {
    use serde_json::json;

    for spaces in SPACE_SEPARATORS
        .chars()
        .map(|ch| ch.to_string())
        .chain([SPACE_SEPARATORS.to_owned()])
    {
        let input = json!({(spaces.clone()): spaces}).to_string();
        let offer = serde_json::from_value(json!({
            "kind":"providerToolRequest","requestId":"blank","toolKind":"other",
            "title":spaces,"tool":spaces,"input":{"kind":"reported","json":input},
            "changes":[{"path":spaces,"oldText":spaces,"newText":spaces}],
            "texts":[spaces,"","\u{a0}x\u{3000}","\u{200b}"],
            "locations":[{"path":spaces,"line":42},{"path":spaces,"line":null}],
            "attachments":[{"kind":"image","name":spaces,"size":null}],
            "options":[]
        }))
        .unwrap();
        let rows = read_rows(&fixture_for(offer), (48, 24), "Approval 1/1");
        assert_eq!(
            rows,
            [
                "The agent asks:",
                "(only spaces)",
                "Tool:",
                "(only spaces)",
                "Input:",
                "Field: (only spaces)",
                "  (only spaces)",
                "Change 1 of 1 ·",
                "(only spaces)",
                "- (only spaces)",
                "+ (only spaces)",
                "The agent adds (1 of 4):",
                "(only spaces)",
                "The agent adds (2 of 4):",
                "(empty)",
                "The agent adds (3 of 4):",
                "│ \u{a0}x\u{3000}",
                "The agent adds (4 of 4):",
                r"│ \u{200b}",
                "Places:",
                "Line 42 ·",
                "(only spaces)",
                "(only spaces)",
                "Not shown here:",
                "image ·",
                "(only spaces)"
            ],
            "{spaces:?}"
        );
    }
}

#[test]
fn control_and_line_separators_remain_visible_even_surrounded_by_spaces() {
    use serde_json::json;

    for (raw, single, multiline) in [
        ("\t", r"\t", r"\t"),
        ("\n", r"\n", "\n"),
        ("\u{b}", r"\x0b", r"\x0b"),
        ("\u{c}", r"\x0c", r"\x0c"),
        ("\r", r"\x0d", r"\x0d"),
        ("\r\n", r"\x0d\n", "\\x0d\n"),
        ("\u{85}", r"\x85", r"\x85"),
        ("\u{2028}", r"\u{2028}", r"\u{2028}"),
        ("\u{2029}", r"\u{2029}", r"\u{2029}"),
    ] {
        for padding in ["", " \u{a0}\u{3000}"] {
            let text = format!("{padding}{raw}{padding}");
            let input = json!({(text.clone()): text}).to_string();
            let mut item = super::from_wire("other", &input, "extra");
            if let Offer::ProviderToolRequest { tool, .. } = &mut item {
                *tool = Some(text);
            }
            let rows = read_rows(&fixture_for(item), (48, 24), "Approval 1/1");
            let mut expected = vec![
                format!("Tool: │ {padding}{single}{padding}"),
                "Input:".into(),
                format!("Field: │ {padding}{single}{padding}"),
            ];
            expected.extend(
                format!("{padding}{multiline}{padding}")
                    .split('\n')
                    .map(|line| format!("│   {line}")),
            );
            let end = rows
                .iter()
                .position(|row| row.starts_with("Change "))
                .unwrap();
            assert_eq!(rows[2..end], expected, "{raw:?} with {padding:?}");
        }
    }
}

#[test]
fn a_change_from_lf_to_crlf_shows_the_added_carriage_return() {
    let mut item = super::from_wire("edit", "{}", "extra");
    if let Offer::ProviderToolRequest { changes, .. } = &mut item {
        changes[0].old_text = Some("\n".into());
        changes[0].new_text = "\r\n".into();
    }
    let rows = read_rows(&fixture_for(item), (48, 24), "Approval 1/1 · edit");
    assert_eq!(
        &rows[3..8],
        ["Change 1 of 2 · │ a", "│ - ", "│ - ", r"│ + \x0d", "│ + "]
    );
}
