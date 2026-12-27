//! Identical draws and a shared wire oracle for the two independent Cargo workspaces.
//! The gateway compares its encoded output with this document. The plugin reads it
//! and must reproduce the original fields on screen.
use crate::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};
use serde_json::{Value, json};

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

pub fn exercise_tool_requests(mut check: impl FnMut(&str, &str, &str, &str, u64, &str)) {
    let mut reach = ReachTracker::new(&KINDS.map(|(name, _)| name));
    let mut counts = [0; 10];
    Hegel::new(|case| {
        let index = case.draw(draw::integers::<usize>().max_value(9));
        let Some(&(kind,suffix)) = KINDS.get(index) else { return };
        let size = case.draw(draw::integers::<usize>().min_value(1).max_value(600));
        let number = case.draw(draw::integers::<u64>());
        let payload = format!("{number}{}", "x".repeat(size));
        let command = if case.draw(draw::integers::<u8>().max_value(1)) == 0 {"command"} else {"CommandLine"};
        let input = format!(r#"{{"__proto__":1.0,"":9007199254740993,"命令":0.5,"{command}":"go\nnow","命令":[{number}, true],"x":"\u202e\u200b\u3164\u0085"}}"#);

        check(kind, suffix, &input, &payload, number, command);
        if let Some(count) = counts.get_mut(index) { *count += 1; }
        reach.mark(kind);
    }).settings(campaign_settings("whole tool requests", 500)).run();
    eprintln!("tool kinds in order {counts:?}");
    reach.assert_all_reached();
    assert!(counts.iter().all(|count| *count >= 5));
}

#[must_use]
pub fn expected_tool_request(kind: &str, input: &str, payload: &str) -> Value {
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
