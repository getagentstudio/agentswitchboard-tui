#![allow(clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::session::router_item_view::ViewedItem;
use serde_json::value::RawValue;

pub(crate) fn raw(json: String) -> RawRouterItem {
    RawRouterItem::from_raw(RawValue::from_string(json).unwrap())
}

pub(crate) fn user_item(id: &str, order: u64, text: &str) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"user","body":{{"kind":"message","sender":"","text":{{"cut":false,"text":"{text}"}}}}}}}}"#
    ))
}

pub(crate) fn assistant_item(
    id: &str,
    order: u64,
    group: &str,
    group_order: u64,
    text: &str,
) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"assistant","group":{{"id":"{group}","order":"{group_order}"}},"body":{{"kind":"message","text":{{"cut":false,"text":"{text}"}}}}}}}}"#
    ))
}

fn usage_item(id: &str, order: u64) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"session","body":{{"kind":"usage","reading":{{}}}}}}}}"#
    ))
}

fn viewed(items: Vec<RawRouterItem>) -> Vec<ViewedItem> {
    items
        .into_iter()
        .map(|item| ViewedItem::read(item).unwrap())
        .collect()
}

/// Feed items oldest-first pages into the assembler newest first, page by page.
fn assemble_pages(
    limits: AssemblyLimits,
    goal: AssemblyGoal,
    pages_newest_first: Vec<Vec<RawRouterItem>>,
) -> (AssemblyOutcome, usize) {
    let mut assembler = MessageAssembler::new(limits, goal);
    let mut pages_read = 0;
    let total = pages_newest_first.len();
    for page in pages_newest_first {
        pages_read += 1;
        // Like the Gateway, push the whole source page; items past the cut become unsent.
        for item in viewed(page).into_iter().rev() {
            assembler.push_older(item).unwrap();
        }
        if assembler.is_finished() {
            break;
        }
        if pages_read == total {
            assembler.history_exhausted();
        }
    }
    (assembler.finish(), pages_read)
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

const ROOMY: AssemblyLimits = AssemblyLimits {
    message_limit: 200,
    byte_limit: ASSEMBLY_BYTES_CANDIDATE,
};

#[test]
fn assembles_three_item_group_split_across_two_source_pages_as_one_message() {
    // Newest page holds the group's two newest items; the older page holds its first item.
    let newest = vec![
        assistant_item("a2", 5, "g1", 4, "second"),
        assistant_item("a3", 6, "g1", 4, "third"),
    ];
    let older = vec![
        user_item("u1", 3, "question"),
        assistant_item("a1", 4, "g1", 4, "first"),
    ];
    let limits = AssemblyLimits {
        message_limit: 1,
        ..ROOMY
    };
    let (outcome, pages) =
        assemble_pages(limits, AssemblyGoal::NewestMessages, vec![newest, older]);
    let AssemblyOutcome::Assembled(page) = outcome else {
        panic!("expected assembled page, got {outcome:?}");
    };
    assert_eq!(pages, 2, "the group's first item lies on the second page");
    assert_eq!(ids(&page.messages), vec![vec!["a1", "a2", "a3"]]);
    assert_eq!(page.oldest_sent_place, Some(4));
    let unsent: Vec<_> = page
        .unsent_newest_first
        .iter()
        .map(|item| item.view.id.as_str())
        .collect();
    assert_eq!(
        unsent,
        vec!["u1"],
        "the overread user item waits in the copy"
    );
}

#[test]
fn never_sends_a_group_whose_first_item_was_not_read() {
    // A cut at the first page would hand out a2+a3 without a1: that must not happen.
    let only_page = vec![
        assistant_item("a2", 5, "g1", 4, "second"),
        assistant_item("a3", 6, "g1", 4, "third"),
    ];
    let mut assembler = MessageAssembler::new(ROOMY, AssemblyGoal::NewestMessages);
    for item in viewed(only_page).into_iter().rev() {
        assert_eq!(
            assembler.push_older(item).unwrap(),
            AssemblyProgress::NeedOlder
        );
    }
    assert!(!assembler.is_finished());
}

#[test]
fn sends_single_384_kib_item_page_whole() {
    let text = "a".repeat(384 * 1024 - 200);
    let big = user_item("big", 1, &text);
    let bytes = big.byte_len() as u64;
    let (outcome, _) = assemble_pages(ROOMY, AssemblyGoal::NewestMessages, vec![vec![big]]);
    let AssemblyOutcome::Assembled(page) = outcome else {
        panic!("expected assembled page, got {outcome:?}");
    };
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.bytes, bytes);
    assert_eq!(page.messages[0][0].as_str().len() as u64, bytes);
}

#[test]
fn refuses_first_message_larger_than_byte_bound_with_zero_items() {
    let chunk = "x".repeat(1024 * 1024);
    let group: Vec<_> = (0..5)
        .map(|index| assistant_item(&format!("a{index}"), 10 + index, "g", 10, &chunk))
        .collect();
    let (outcome, _) = assemble_pages(ROOMY, AssemblyGoal::NewestMessages, vec![group]);
    match outcome {
        AssemblyOutcome::MessageTooLarge { needed_bytes } => {
            assert!(needed_bytes > ASSEMBLY_BYTES_CANDIDATE);
        }
        other => panic!("a >4 MiB group must be refused whole, got {other:?}"),
    }
}

#[test]
fn shortens_page_at_byte_bound_on_a_whole_message_boundary() {
    let chunk = "y".repeat(300);
    let items: Vec<_> = (1..=10)
        .map(|index| user_item(&format!("u{index}"), index, &chunk))
        .collect();
    let one = items[0].byte_len() as u64;
    let limits = AssemblyLimits {
        message_limit: 200,
        byte_limit: one * 3 + one / 2,
    };
    let (outcome, _) = assemble_pages(limits, AssemblyGoal::NewestMessages, vec![items]);
    let AssemblyOutcome::Assembled(page) = outcome else {
        panic!("expected a short page, got {outcome:?}");
    };
    assert_eq!(
        ids(&page.messages),
        vec![vec!["u8"], vec!["u9"], vec!["u10"]]
    );
    assert_eq!(page.oldest_sent_place, Some(8));
}

#[test]
fn usage_reading_travels_with_the_assistant_group_older_than_it() {
    let items = vec![
        user_item("u1", 1, "q"),
        assistant_item("a1", 2, "g", 2, "answer"),
        usage_item("use1", 3),
    ];
    let limits = AssemblyLimits {
        message_limit: 1,
        ..ROOMY
    };
    let (outcome, _) = assemble_pages(limits, AssemblyGoal::NewestMessages, vec![items]);
    let AssemblyOutcome::Assembled(page) = outcome else {
        panic!("expected page, got {outcome:?}");
    };
    assert_eq!(ids(&page.messages), vec![vec!["a1", "use1"]]);
}

#[test]
fn through_item_reports_hit_depth_and_refuses_past_the_limit() {
    let items: Vec<_> = (1..=10)
        .map(|index| user_item(&format!("u{index}"), index, "m"))
        .collect();
    let at_limit = AssemblyLimits {
        message_limit: 4,
        ..ROOMY
    };
    let goal = AssemblyGoal::ThroughItem {
        item_id: "u7".into(),
    };
    let (outcome, _) = assemble_pages(at_limit, goal.clone(), vec![items.clone()]);
    let AssemblyOutcome::Assembled(page) = outcome else {
        panic!("depth 4 must fit a limit of 4, got {outcome:?}");
    };
    assert_eq!(page.hit_depth, Some(4));
    assert_eq!(page.messages.len(), 4);

    let below = AssemblyLimits {
        message_limit: 3,
        ..ROOMY
    };
    let (outcome, _) = assemble_pages(below, goal, vec![items.clone()]);
    assert_eq!(outcome, AssemblyOutcome::HitTooDeep);

    let missing = AssemblyGoal::ThroughItem {
        item_id: "gone".into(),
    };
    let (outcome, _) = assemble_pages(ROOMY, missing, vec![items]);
    assert_eq!(outcome, AssemblyOutcome::HitMissing);
}

#[test]
fn refuses_items_that_do_not_descend() {
    let mut assembler = MessageAssembler::new(ROOMY, AssemblyGoal::NewestMessages);
    let mut items = viewed(vec![user_item("u1", 1, "a"), user_item("u2", 2, "b")]);
    let older = items.remove(0);
    assembler.push_older(older).unwrap();
    assert_eq!(
        assembler.push_older(items.remove(0)),
        Err(ItemsOutOfOrder),
        "a newer item after an older one is a source fault"
    );
}

/// Property: for every generated history of user messages and assistant groups, every page
/// boundary falls between whole messages, the page never exceeds its bounds, and paging older
/// from each boundary visits every item exactly once.
#[test]
fn paging_any_history_visits_every_item_once_in_whole_messages() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _case in 0..200 {
        let mut history = Vec::new();
        let mut membership = Vec::new();
        let mut order = 1_u64;
        let messages = 1 + next() % 40;
        for message in 0..messages {
            if next() % 2 == 0 {
                history.push(user_item(&format!("u{order}"), order, "q"));
                membership.push(format!("m{message}"));
                order += 1;
            } else {
                let start = order;
                for _ in 0..(1 + next() % 4) {
                    history.push(assistant_item(
                        &format!("a{order}"),
                        order,
                        &format!("g{message}"),
                        start,
                        "x",
                    ));
                    membership.push(format!("m{message}"));
                    order += 1;
                }
            }
        }
        let limit = 1 + (next() % 7) as u32;
        let page_items = 1 + (next() % 5) as usize;
        let limits = AssemblyLimits {
            message_limit: limit,
            byte_limit: ASSEMBLY_BYTES_CANDIDATE,
        };
        let mut seen = Vec::new();
        let mut before = u64::MAX;
        loop {
            let older: Vec<_> = history
                .iter()
                .filter(|item| ViewedItem::read((*item).clone()).unwrap().view.order < before)
                .cloned()
                .collect();
            if older.is_empty() {
                break;
            }
            let pages: Vec<Vec<RawRouterItem>> = older
                .rchunks(page_items)
                .map(<[RawRouterItem]>::to_vec)
                .collect();
            let (outcome, _) = assemble_pages(limits, AssemblyGoal::NewestMessages, pages);
            let AssemblyOutcome::Assembled(page) = outcome else {
                panic!("generated history must assemble, got {outcome:?}");
            };
            assert!(!page.messages.is_empty());
            assert!(page.messages.len() as u32 <= limit);
            for message in &page.messages {
                let owners: std::collections::BTreeSet<_> = message
                    .iter()
                    .map(|item| {
                        let order = ViewedItem::read(item.clone()).unwrap().view.order;
                        membership[(order - 1) as usize].clone()
                    })
                    .collect();
                assert_eq!(owners.len(), 1, "a page message mixes two messages");
                let owner = owners.into_iter().next().unwrap();
                let whole = membership.iter().filter(|m| **m == owner).count();
                assert_eq!(message.len(), whole, "message {owner} was cut");
                for item in message {
                    seen.push(ViewedItem::read(item.clone()).unwrap().view.order);
                }
            }
            before = page.oldest_sent_place.unwrap();
        }
        seen.sort_unstable();
        let expected: Vec<u64> = (1..order).collect();
        assert_eq!(seen, expected, "paging must visit every item exactly once");
    }
}
