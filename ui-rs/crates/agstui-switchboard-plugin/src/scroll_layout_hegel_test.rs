use super::{NAME, tests::fixture_for};
use crate::fixture::{plain, text};
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval as Offer;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, TestCase, generators as draw};
use serde_json::json;
use std::cell::Cell;

#[test]
fn scrolling_preserves_the_sanitized_document() {
    let mut reach = ReachTracker::new(&[
        "approval", "question", "wrapped", "overflow", "fits", "up", "down", "pageup", "pagedown",
        "home", "end", "j", "k", "locked", "allowed",
    ]);
    Hegel::new(|case| scroll_history(case, &mut reach))
        .settings(campaign_settings("switchboard scroll", 1000))
        .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}

fn scroll_history(case: TestCase, reach: &mut ReachTracker) {
    let keys = ["up", "down", "pageup", "pagedown", "home", "end", "j", "k"];
    let cols = case.draw(draw::integers::<u16>().min_value(32).max_value(140));
    let rows = case.draw(draw::integers::<u16>().min_value(12).max_value(50));
    let width = usize::from(cols - 6);
    let count = case.draw(draw::integers::<usize>().max_value(80));
    let question = case.draw(draw::integers::<u8>().max_value(1)) == 1;
    let length = case.draw(draw::integers::<usize>().max_value(1024));
    let seed = case.draw(draw::integers::<u64>());
    let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~/?&=";
    let period = case.draw(draw::integers::<usize>().min_value(1).max_value(32));
    let pattern = (0..period)
        .map(|_| {
            let index = case.draw(draw::integers::<usize>().max_value(alphabet.len() - 1));
            char::from(alphabet[index])
        })
        .collect::<String>();
    let suffix = pattern.chars().cycle().take(length).collect::<String>();
    let url = format!("https://example.org/{suffix}");

    let mut raw = String::new();
    for n in 0..count {
        let row = format!("item {seed:x}-{n}");
        raw.push_str(&format!("\x1b[31m{row}\x1b[0m\u{202e}\x1b]0;hidden\x07\n"));
    }
    raw.push_str(&format!("\u{2066}{url}\u{2069}\x1b]0;hidden\x1b\\"));
    let safe = agstui_projection::SanitizedText::escape_controls(&raw);
    // Generated visible text is ASCII. A word that fits moves to the next
    // row intact, while a longer token fills all remaining cells first.
    let width = width - 2;
    let bar = |row: String| format!("│ {row}");
    let mut expected = vec!["The agent asks:".to_owned()];
    if !question {
        expected.extend([bar("Read".into()), "Its description:".into()]);
    }
    for paragraph in safe.as_str().split('\n') {
        let mut line = String::new();
        for token in paragraph.split_inclusive(' ') {
            let word = token.trim_end().len();
            if word <= width && word + line.len() > width {
                expected.push(bar(std::mem::take(&mut line)));
            }
            line.push_str(token);
            while line.len() > width {
                let rest = line.split_off(width);
                expected.push(bar(std::mem::replace(&mut line, rest)));
            }
        }
        expected.push(bar(line));
    }
    let item = if question {
        json!({"kind":"providerQuestion","requestId":"Q","prompt":raw,
                "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]})
    } else {
        json!({"kind":"providerApproval","requestId":"A","title":"Read","description":raw,"options":[
            {"id":1,"label":"once","effect":"allow","lasts":"thisRequest","allowAlways":false},
            {"id":2,"label":"always","effect":"allow","lasts":"keptUntilChanged","allowAlways":true},
            {"id":3,"label":"deny","effect":"decline","lasts":"thisRequest","allowAlways":false}
        ]})
    };
    if question {
        expected.push(bar("Name *".into()));
    }
    let fixture = fixture_for(serde_json::from_value::<Offer>(item).unwrap());
    // Three rows for the frame, one heading, a divider, three actions and a close row.
    let page = usize::from(rows) - 3 - 6;
    let last = expected.len().saturating_sub(page);
    let read_to_end = Cell::new(false);
    let check = |offset: usize| {
        let tree = fixture.view(NAME, (cols, rows));
        let children = tree.children();
        assert_eq!(
            text(children.last().unwrap()),
            if question {
                "Esc close"
            } else if text(&tree).contains("> ") {
                "Enter confirm · Esc close"
            } else {
                "← → choose · Esc close"
            }
        );
        assert!(plain(&text(&tree)));
        // A request can be allowed from the first time its last row is on the screen.
        read_to_end.set(read_to_end.get() || offset == last);
        if !question {
            fixture.tap_and_confirm(NAME, "once");
        } else {
            fixture.key(NAME, "a");
        }
        assert_eq!(
            fixture.actions.try_recv().is_ok(),
            !question && read_to_end.get()
        );
        let actual = children
            .iter()
            .filter(|node| node.id().unwrap().starts_with("line-"))
            .map(text)
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            expected[offset..(offset + page).min(expected.len())]
        );
        actual
    };
    let mut all = check(0);
    let mut offset = 0;
    while offset < last {
        fixture.key(NAME, "pagedown");
        let next = (offset + page).min(last);
        all.extend(check(next).into_iter().skip(page - (next - offset)));
        offset = next;
    }
    assert_eq!(all, expected);
    let mut rendered = all.iter().flat_map(|row| row.chars());
    for ch in raw.chars().filter(|ch| ch.is_ascii() && !ch.is_control()) {
        assert!(rendered.any(|value| value == ch));
    }
    if url.len() > width {
        reach.mark("wrapped");
    }
    reach.mark(if question { "question" } else { "approval" });
    reach.mark(if last > 0 { "overflow" } else { "fits" });
    if !question {
        reach.mark(if last > 0 { "locked" } else { "allowed" });
    }
    for _ in 0..case.draw(draw::integers::<u8>().min_value(1).max_value(32)) {
        let key = keys[case.draw(draw::integers::<usize>().max_value(keys.len() - 1))];
        if matches!(key, "j" | "k") {
            fixture.event(NAME, json!({"type":"key","key":key,"text":key}));
        } else {
            fixture.key(NAME, key);
        }
        offset = match key {
            "up" if question => 0,
            "down" if question => (offset + 1).min(last),
            "up" | "down" | "j" | "k" => offset,
            "pageup" => offset.saturating_sub(page),
            "pagedown" => (offset + page).min(last),
            "home" => 0,
            "end" => last,
            _ => panic!("unmodelled key"),
        };
        check(offset);
        reach.mark(key);
    }
}
