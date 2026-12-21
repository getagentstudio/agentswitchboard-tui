use super::*;
use crate::session::message_assembler::tests::{assistant_item, raw, user_item};
use crate::session::page_service::ReadLimits;

fn window(items: Vec<RawRouterItem>) -> Vec<ViewedItem> {
    items
        .into_iter()
        .map(|item| ViewedItem::read(item).unwrap())
        .collect()
}

fn ids(messages: &[Vec<RawRouterItem>]) -> Vec<Vec<String>> {
    messages
        .iter()
        .map(|message| {
            message
                .iter()
                .map(|item| ViewedItem::read(item.clone()).unwrap().view.id)
                .collect()
        })
        .collect()
}

/// A user item of exactly `bytes` bytes.
fn sized_user(id: &str, place: u64, bytes: usize) -> RawRouterItem {
    let prefix = user_item(id, place, "").byte_len();
    user_item(id, place, &"a".repeat(bytes - prefix))
}

/// Review F02: seven 389,277-byte messages around `u4` at the default page budget. Newest-first
/// greedy filling spent the budget on `u5`..`u7` and answered without the hit; the hit's message
/// is always sent, with the nearest neighbours that still fit.
#[test]
fn a_context_page_always_holds_its_hit_and_fills_neighbours_within_the_budget() {
    let items = (1..=7)
        .map(|place| sized_user(&format!("u{place}"), place, 389_277))
        .collect();
    let limits = AssemblyLimits {
        message_limit: 7,
        byte_limit: ReadLimits::CANDIDATE.page_bytes,
    };

    let outcome = assemble_around(window(items), "u4", limits).unwrap();

    let AroundOutcome::Assembled(around) = outcome else {
        panic!("the hit fits the budget: {outcome:?}");
    };
    assert_eq!(
        ids(&around.messages),
        vec![vec!["u3"], vec!["u4"], vec!["u5"]]
    );
    assert!(around.older_left_out && around.newer_left_out);
}

#[test]
fn a_tight_budget_still_sends_the_hit_alone() {
    let items = (1..=7)
        .map(|place| user_item(&format!("u{place}"), place, "context"))
        .collect();
    let one = user_item("u4", 4, "context").byte_len() as u64;
    let limits = AssemblyLimits {
        message_limit: 7,
        byte_limit: one + one / 2,
    };

    let outcome = assemble_around(window(items), "u4", limits).unwrap();

    let AroundOutcome::Assembled(around) = outcome else {
        panic!("the hit fits alone: {outcome:?}");
    };
    assert_eq!(ids(&around.messages), vec![vec!["u4"]]);
}

#[test]
fn the_message_limit_bounds_the_neighbours_newer_first() {
    let items = (1..=7)
        .map(|place| user_item(&format!("u{place}"), place, "context"))
        .collect();
    let limits = AssemblyLimits {
        message_limit: 2,
        byte_limit: ReadLimits::CANDIDATE.page_bytes,
    };

    let outcome = assemble_around(window(items), "u4", limits).unwrap();

    let AroundOutcome::Assembled(around) = outcome else {
        panic!("two messages fit: {outcome:?}");
    };
    assert_eq!(ids(&around.messages), vec![vec!["u4"], vec!["u5"]]);
}

#[test]
fn a_hit_message_larger_than_the_budget_is_refused_and_a_missing_hit_reported() {
    let items = vec![
        user_item("u1", 1, "before"),
        sized_user("u2", 2, 4_000),
        user_item("u3", 3, "after"),
    ];
    let limits = AssemblyLimits {
        message_limit: 7,
        byte_limit: 3_000,
    };

    let too_large = assemble_around(window(items.clone()), "u2", limits).unwrap();
    let missing = assemble_around(window(items), "gone", limits).unwrap();

    assert_eq!(
        too_large,
        AroundOutcome::HitTooLarge {
            needed_bytes: 4_000
        }
    );
    assert_eq!(missing, AroundOutcome::HitMissing);
}

#[test]
fn a_hit_inside_an_assistant_group_brings_the_whole_group_with_its_usage_reading() {
    let usage = raw(
        r#"{"id":"s5","turn":"t","order":"5","firstSeenAtMs":1700000000000,"body":{"kind":"session","body":{"kind":"usage","reading":{}}}}"#
            .to_owned(),
    );
    let items = vec![
        user_item("u1", 1, "question"),
        assistant_item("a2", 2, "g", 2, "first part"),
        assistant_item("a3", 3, "g", 2, "the hit part"),
        assistant_item("a4", 4, "g", 2, "last part"),
        usage,
        user_item("u6", 6, "next question"),
    ];
    let group_bytes: u64 = ["a2", "a3", "a4"]
        .iter()
        .zip([(2, "first part"), (3, "the hit part"), (4, "last part")])
        .map(|(id, (place, text))| assistant_item(id, place, "g", 2, text).byte_len() as u64)
        .sum();
    let limits = AssemblyLimits {
        message_limit: 7,
        byte_limit: group_bytes + 400,
    };

    let outcome = assemble_around(window(items), "a3", limits).unwrap();

    let AroundOutcome::Assembled(around) = outcome else {
        panic!("the group fits: {outcome:?}");
    };
    let sent = ids(&around.messages);
    assert!(
        sent.contains(&vec!["a2".into(), "a3".into(), "a4".into(), "s5".into()]),
        "the hit's whole message, usage reading included: {sent:?}"
    );
}
