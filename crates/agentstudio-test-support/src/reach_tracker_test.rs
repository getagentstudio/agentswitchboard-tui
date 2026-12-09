use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use hegel::generators as gs;

use super::ReachTracker;

/// Run `action` and return its panic message, or `None` when it returned.
fn panic_message(action: impl FnOnce()) -> Option<String> {
    let payload = catch_unwind(AssertUnwindSafe(action)).err()?;
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .or_else(|| Some("<non-text panic payload>".to_owned()))
}

/// Labels are `&'static str` in the contract; generated text is leaked for the
/// test's lifetime so any label text can be drawn.
fn leak_labels(labels: Vec<String>) -> Vec<&'static str> {
    labels
        .into_iter()
        .map(|label| &*Box::leak(label.into_boxed_str()))
        .collect()
}

fn draw_distinct_labels(case: &hegel::TestCase, min_size: usize) -> Vec<&'static str> {
    leak_labels(case.draw(gs::vecs(gs::text()).min_size(min_size).unique(true)))
}

#[test]
fn an_unmarked_label_fails_the_receipt_and_is_named() {
    let mut tracker = ReachTracker::new(&["accepted", "refused"]);
    tracker.mark("accepted");

    let message = panic_message(|| tracker.assert_all_reached());

    assert_eq!(
        message.as_deref(),
        Some(
            "unreached labels (1/2): [\"refused\"]; reach counts: {\"accepted\": 1, \"refused\": 0}"
        )
    );
}

#[test]
fn an_empty_requirement_is_trivially_reached() {
    assert_eq!(
        panic_message(|| ReachTracker::new(&[]).assert_all_reached()),
        None
    );
}

/// Any history of marks over any declared label set: the receipt passes exactly
/// when every declared label was marked, names exactly the unmarked ones
/// otherwise, and its `Debug` counts equal the number of marks per label.
#[hegel::test(test_cases = 300)]
fn receipt_matches_the_marked_history(case: hegel::TestCase) {
    let declared = draw_distinct_labels(&case, 1);
    let mark_positions: Vec<usize> = case.draw(gs::vecs(
        gs::integers::<usize>().max_value(declared.len() - 1),
    ));

    let mut tracker = ReachTracker::new(&declared);
    let mut expected_counts: BTreeMap<&'static str, usize> =
        declared.iter().map(|&label| (label, 0)).collect();
    for &position in &mark_positions {
        tracker.mark(declared[position]);
        *expected_counts.entry(declared[position]).or_default() += 1;
    }

    let expected_unreached: Vec<&str> = expected_counts
        .iter()
        .filter_map(|(&label, &count)| (count == 0).then_some(label))
        .collect();
    let message = panic_message(|| tracker.assert_all_reached());
    if expected_unreached.is_empty() {
        assert_eq!(message, None, "every declared label was marked");
    } else {
        let expected_message = format!(
            "unreached labels ({}/{}): {expected_unreached:?}; reach counts: {expected_counts:?}",
            expected_unreached.len(),
            expected_counts.len(),
        );
        assert_eq!(message, Some(expected_message));
    }
    assert_eq!(
        format!("{tracker:?}"),
        format!("ReachTracker {{ counts: {expected_counts:?} }}")
    );
}

/// Declaring any label twice, anywhere in the list, is refused at construction.
#[hegel::test(test_cases = 200)]
fn duplicate_declarations_are_refused(case: hegel::TestCase) {
    let mut declared = draw_distinct_labels(&case, 1);
    let duplicated = declared[case.draw(gs::integers::<usize>().max_value(declared.len() - 1))];
    let position: usize = case.draw(gs::integers::<usize>().max_value(declared.len()));
    declared.insert(position, duplicated);

    let message = panic_message(|| {
        let _tracker = ReachTracker::new(&declared);
    });

    assert!(
        message
            .as_deref()
            .is_some_and(|text| text.contains("duplicate reach label")),
        "{message:?}"
    );
}

/// Marking any label outside the declared set panics and names that label,
/// whatever was declared and marked before it.
#[hegel::test(test_cases = 200)]
fn undeclared_labels_are_always_refused(case: hegel::TestCase) {
    let declared = draw_distinct_labels(&case, 0);
    let stray: String = case.draw(gs::text());
    case.assume(!declared.contains(&stray.as_str()));
    let stray = leak_labels(vec![stray])[0];
    let mut tracker = ReachTracker::new(&declared);
    for &label in &declared {
        tracker.mark(label);
    }

    let message = panic_message(|| tracker.mark(stray));

    assert_eq!(message, Some(format!("unknown reach label: {stray}")));
}
