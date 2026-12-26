use super::{changed_lines, unified_diff};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{TestCase, generators as gs};

/// Rebuilds the new text from the old one and the hunk, checking the header's own counts.
fn apply(old: &str, patch: &str) -> String {
    let (header, body) = patch.split_once('\n').unwrap();
    let numbers: Vec<usize> = header
        .trim_matches(['@', ' ', '-'])
        .split([' ', ',', '+'])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().unwrap())
        .collect();
    let [old_start, old_count, new_start, new_count] = numbers[..] else {
        panic!("bad header {header}")
    };
    let old: Vec<&str> = old.split_inclusive('\n').collect();
    let before = if old_count == 0 {
        old_start
    } else {
        old_start - 1
    };
    assert_eq!(
        before,
        if new_count == 0 {
            new_start
        } else {
            new_start - 1
        }
    );
    let mut kept: Vec<String> = Vec::new();
    let mut added: Vec<String> = Vec::new();
    let mut last = ' ';
    for line in body.split_inclusive('\n') {
        let sign = line.chars().next().unwrap();
        if sign == '\\' {
            for (signs, side) in [([' ', '-'], &mut kept), ([' ', '+'], &mut added)] {
                if signs.contains(&last) {
                    side.last_mut().unwrap().pop();
                }
            }
            continue;
        }
        if sign != '+' {
            kept.push(line.strip_prefix(sign).unwrap().to_owned());
        }
        if sign != '-' {
            added.push(line.strip_prefix(sign).unwrap().to_owned());
        }
        last = sign;
    }
    assert_eq!((kept.len(), added.len()), (old_count, new_count));
    assert_eq!(kept, old[before..before + old_count]);
    let context = body.lines().filter(|line| line.starts_with(' ')).count();
    assert_eq!(
        changed_lines(patch),
        (new_count - context, old_count - context)
    );
    let mut new = old[..before].concat();
    new.push_str(&added.concat());
    new.push_str(&old[before + old_count..].concat());
    new
}

/// Catches a wrong range, a lost line, and a missing or extra final newline.
#[test]
fn a_hunk_applied_to_the_old_text_gives_the_new_text() {
    let mut reach = ReachTracker::new(&[
        "equal",
        "from empty",
        "to empty",
        "no final newline",
        "context cut",
        "single line",
    ]);
    hegel::Hegel::new(|tc: TestCase| {
        let most = tc.draw(gs::sampled_from(vec![1, 12]));
        let lines = || gs::vecs(gs::sampled_from(vec!["a", "b", "-", "+c", ""])).max_size(most);
        let (before, after) = (tc.draw(lines()), tc.draw(lines()));
        let side = |changed: Vec<&str>, end: bool| {
            let mut text = [before.clone(), changed, after.clone()].concat().join("\n");
            if end {
                text.push('\n');
            }
            text
        };
        let empty = tc.draw(gs::integers::<u8>().max_value(9));
        let old = if empty == 0 {
            String::new()
        } else {
            side(tc.draw(lines()), tc.draw(gs::booleans()))
        };
        let new = if empty == 1 {
            String::new()
        } else {
            side(tc.draw(lines()), tc.draw(gs::booleans()))
        };
        let Some(patch) = unified_diff(&old, &new) else {
            reach.mark("equal");
            assert_eq!(old, new);
            return;
        };
        if old.is_empty() {
            reach.mark("from empty");
        }
        if new.is_empty() {
            reach.mark("to empty");
        }
        if !old.contains('\n') && !new.contains('\n') {
            reach.mark("single line");
        }
        if patch.contains("\n\\ No newline") {
            reach.mark("no final newline");
        }
        if !patch.starts_with("@@ -1,") && !old.is_empty() && !new.is_empty() {
            reach.mark("context cut");
        }
        assert_eq!(apply(&old, &patch), new);
    })
    .settings(campaign_settings("line diff", 1000))
    .run();
    reach.assert_all_reached();
}

/// Catches file headers counted as changes, and a removed `-- ` line missed.
#[test]
fn only_lines_inside_a_hunk_are_counted() {
    let patch = "--- a/x\n+++ b/x\n@@ -1,2 +1 @@\n--- comment\n-old\n+new\n same\n";
    assert_eq!(changed_lines(patch), (1, 2));
    assert_eq!(changed_lines("Binary files differ"), (0, 0));
}
