//! Identical draws and a shared wire oracle for the two independent Cargo workspaces.
//! The gateway compares its encoded output with this document. The plugin reads it
//! and must reproduce the original fields on screen.
use crate::{ReachTracker, campaign_settings};
use hegel::{Hegel, TestCase, generators as draw};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const KINDS: [(&str, &str); 10] = [
    ("execute", " · run a command"),
    ("read", " · read"),
    ("edit", " · edit"),
    ("delete", " · delete"),
    ("move", " · move"),
    ("search", " · search"),
    ("think", " · think"),
    ("fetch", " · fetch"),
    ("switchMode", " · change mode"),
    ("other", ""),
];

pub struct ToolRequestCase {
    pub central_offer: Value,
    pub wire: Value,
    pub heading_suffix: &'static str,
    pub input: DrawnInput,
}

pub enum DrawnInput {
    NotReported,
    AsSent(String),
    Members(Vec<(String, String)>),
}

fn word(case: &TestCase) -> String {
    let mut result = String::new();
    for _ in 0..case.draw(draw::integers::<u8>().min_value(1).max_value(3)) {
        let part = case.draw(draw::sampled_from(&[
            "",
            " ",
            "   ",
            "\n",
            "\t",
            "first\nsecond",
            "path:",
            "│ x",
            "  command:",
            "command",
            "CommandLine",
            "__proto__",
            "命令",
            "sample.rs",
            "arg",
            "true",
            "Line 42 · ",
            "The agent adds:",
            "- ",
            "+ ",
            "(empty)",
            " · 1.5 MB",
            "\u{202e}",
            "\u{200b}",
            "\u{3164}",
            "\u{85}",
            "\x1b[31m",
            "\r",
        ]));
        result.push_str(part);
    }
    if case.draw(draw::integers::<u8>().max_value(12)) == 1 {
        result.push_str(&"z".repeat(case.draw(draw::integers::<usize>().max_value(180))));
    }
    result
}

fn optional_word(case: &TestCase) -> Option<String> {
    case.draw(draw::booleans()).then(|| word(case))
}

const FIELD_PREFIXES: [&str; 6] = [
    "\u{a0}",
    "\u{2000}",
    "\u{3000}",
    "\u{2800}",
    "\t",
    "Field: │ x",
];

fn member_text(case: &TestCase) -> String {
    let prefix = if case.draw(draw::booleans()) {
        case.draw(draw::sampled_from(&FIELD_PREFIXES))
    } else {
        ""
    };
    format!("{prefix}{}", word(case))
}

fn member_value(case: &TestCase) -> (String, String) {
    let raw = match case.draw(draw::integers::<u8>().max_value(9)) {
        0 => case.draw(draw::integers::<i64>()).to_string(),
        1 => case
            .draw(draw::sampled_from(&[
                "1.0",
                "0.5",
                "9007199254740993",
                "-0.00",
                "1E+2",
            ]))
            .to_owned(),
        2 => case
            .draw(draw::sampled_from(&["false", "true", "null"]))
            .to_owned(),
        3 => format!(r#"[{}, true, {{"a": 1.00}}]"#, json!(word(case))),
        4 => format!(r#"{{"n":0.50,"n":[null, {}]}}"#, json!(word(case))),
        _ => {
            let decoded = member_text(case);
            return (json!(decoded).to_string(), decoded);
        }
    };
    (raw.clone(), raw)
}

fn draw_input(case: &TestCase, reach: &mut ReachTracker) -> (Value, DrawnInput) {
    match case.draw(draw::integers::<u8>().max_value(9)) {
        0 => {
            reach.mark("missing");
            (json!({"kind":"notReported"}), DrawnInput::NotReported)
        }
        1 => {
            reach.mark("non-object");
            let raw = format!("[{}, 9007199254740993]", json!(word(case)));
            (
                json!({"kind":"reported","json":raw}),
                DrawnInput::AsSent(raw),
            )
        }
        _ => {
            let count = case.draw(draw::integers::<usize>().max_value(6));
            let mut entries = Vec::new();
            let mut members: Vec<(String, String)> = Vec::new();
            for _ in 0..count {
                let name = match case.draw(draw::integers::<u8>().max_value(6)) {
                    0 => "command".into(),
                    1 => "CommandLine".into(),
                    2 if !members.is_empty() => case.draw(draw::sampled_from(members.as_slice())).0,
                    _ => member_text(case),
                };
                if members.iter().any(|(previous, _)| *previous == name) {
                    reach.mark("duplicate");
                }
                let (raw, shown) = member_value(case);
                entries.push(format!("{}:{}", json!(name), raw));
                members.push((name, shown));
            }
            if count == 0 {
                reach.mark("empty-object");
            }
            if count == 6 {
                reach.mark("six-members");
            }
            let raw = format!("{{{}}}", entries.join(","));
            (
                json!({"kind":"reported","json":raw}),
                DrawnInput::Members(members),
            )
        }
    }
}

#[derive(Default)]
struct Combinations {
    options: BTreeSet<(&'static str, &'static str)>,
    attachments: BTreeSet<(&'static str, bool, bool)>,
    name_prefixes: BTreeSet<&'static str>,
    value_prefixes: BTreeSet<&'static str>,
}

fn draw_options(
    case: &TestCase,
    reach: &mut ReachTracker,
    combinations: &mut Combinations,
) -> (Vec<Value>, Vec<Value>) {
    let first = case.draw(draw::integers::<u16>().max_value(254));
    let count = case.draw(draw::integers::<u16>().min_value(1).max_value(6));
    (0..count)
        .map(|index| {
            let id = (first + index) % 255 + 1;
            let label = word(case);
            let effect = case.draw(draw::sampled_from(&["allow", "decline", "abort"]));
            let lifetime = case.draw(draw::sampled_from(&[
                "thisRequest",
                "thisTurn",
                "thisSession",
                "keptUntilChanged",
                "notVerified",
            ]));
            let lasts = match lifetime {
                "thisTurn" | "thisSession" => {
                    let kept = case.draw(draw::sampled_from(&["nowhere", "agentMemory"]));
                    json!({"kind":lifetime,"kept":kept})
                }
                "keptUntilChanged" => {
                    let kept =
                        case.draw(draw::sampled_from(&["agentRulesFile", "agentSettingsFile"]));
                    json!({"kind":lifetime,"kept":kept})
                }
                _ => json!({"kind":lifetime}),
            };
            combinations.options.insert((effect, lifetime));
            reach.mark(effect);
            reach.mark(lifetime);
            (
                json!({"id":id,"label":label,"effect":effect,"lasts":lasts}),
                json!({"id":id,"label":label,"effect":effect,"lasts":lifetime,
                "allowAlways":effect=="allow" && lifetime=="keptUntilChanged"}),
            )
        })
        .unzip()
}

fn draw_request(
    case: &TestCase,
    kind: &str,
    heading_suffix: &'static str,
    reach: &mut ReachTracker,
    combinations: &mut Combinations,
) -> ToolRequestCase {
    let title = word(case);
    let tool = optional_word(case);
    let (reported, input) = draw_input(case, reach);
    if let DrawnInput::Members(members) = &input {
        for (name, value) in members {
            for prefix in FIELD_PREFIXES {
                if name.starts_with(prefix) && !name.trim().is_empty() {
                    combinations.name_prefixes.insert(prefix);
                }
                if value.starts_with(prefix) && !value.trim().is_empty() {
                    combinations.value_prefixes.insert(prefix);
                }
            }
        }
    }
    let count = || case.draw(draw::integers::<u8>().max_value(4));
    let changes = (0..count())
        .map(|_| {
            json!({
                "path":word(case),"oldText":optional_word(case),"newText":word(case)
            })
        })
        .collect::<Vec<_>>();
    if changes.len() == 4 {
        reach.mark("four-changes");
    }
    if changes.is_empty() {
        reach.mark("no-changes");
    }
    let texts = (0..count()).map(|_| word(case)).collect::<Vec<_>>();
    if texts.len() == 1 {
        reach.mark("one-text");
    }
    let locations = (0..count())
        .map(|_| {
            let path = word(case);
            let line = case
                .draw(draw::booleans())
                .then(|| case.draw(draw::integers::<u32>()));
            json!({"path":path,"line":line})
        })
        .collect::<Vec<_>>();
    let attachments = (0..count())
        .map(|_| {
            let kind = case.draw(draw::sampled_from(&[
                "image", "audio", "resource", "terminal",
            ]));
            let name = optional_word(case);
            let size = case
                .draw(draw::booleans())
                .then(|| case.draw(draw::integers::<u64>()));
            combinations
                .attachments
                .insert((kind, name.is_some(), size.is_some()));
            reach.mark(kind);
            reach.mark(match (name.is_some(), size.is_some()) {
                (false, false) => "bare",
                (true, false) => "named",
                (false, true) => "sized",
                (true, true) => "both",
            });
            json!({"kind":kind,"name":name,"size":size})
        })
        .collect::<Vec<_>>();
    let (options, screen_options) = draw_options(case, reach, combinations);
    ToolRequestCase {
        central_offer: json!({
            "kind":kind,"title":title,"tool":tool,"input":reported,"changes":changes,
            "texts":texts,"locations":locations,"attachments":attachments,"options":options
        }),
        wire: json!({
            "kind":"providerToolRequest","requestId":"01938a3e-7c2d-7a11-8b22-3344556678b1",
            "toolKind":kind,"title":title,"tool":tool,"input":reported,"changes":changes,
            "texts":texts,"locations":locations,"attachments":attachments,"options":screen_options
        }),
        heading_suffix,
        input,
    }
}

pub fn exercise_tool_requests(mut check: impl FnMut(ToolRequestCase)) {
    let mut reach = ReachTracker::new(&[
        "missing",
        "non-object",
        "empty-object",
        "six-members",
        "duplicate",
        "no-changes",
        "four-changes",
        "one-text",
        "image",
        "audio",
        "resource",
        "terminal",
        "bare",
        "named",
        "sized",
        "both",
        "allow",
        "decline",
        "abort",
        "thisRequest",
        "thisTurn",
        "thisSession",
        "keptUntilChanged",
        "notVerified",
    ]);
    let mut counts = BTreeMap::from(KINDS.map(|(kind, _)| (kind, 0usize)));
    let mut combinations = Combinations::default();
    Hegel::new(|case| {
        let (kind, suffix) = case.draw(draw::sampled_from(&KINDS));
        check(draw_request(
            &case,
            kind,
            suffix,
            &mut reach,
            &mut combinations,
        ));
        *counts.entry(kind).or_default() += 1;
    })
    .settings(campaign_settings("whole tool requests", 500))
    .run();
    eprintln!("tool kinds {counts:?} {reach:?}");
    eprintln!(
        "option effect/lifetime pairs {}, attachment shapes {}",
        combinations.options.len(),
        combinations.attachments.len()
    );
    reach.assert_all_reached();
    let required = BTreeSet::from(FIELD_PREFIXES);
    assert_eq!(combinations.name_prefixes, required);
    assert_eq!(combinations.value_prefixes, required);
    eprintln!("field name and value prefixes {required:?}");
    assert_eq!(
        combinations.options.len(),
        3 * 5,
        "{:?}",
        combinations.options
    );
    assert_eq!(
        combinations.attachments.len(),
        4 * 2 * 2,
        "{:?}",
        combinations.attachments
    );
    assert!(counts.values().all(|count| *count >= 5));
}
