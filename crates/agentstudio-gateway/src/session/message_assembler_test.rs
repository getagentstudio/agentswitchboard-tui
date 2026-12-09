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

/// The paging campaign's first shrink: a usage reading with a user message directly older is a
/// message of its own, and with a one-message limit it is the whole page, not a refusal.
#[test]
fn a_standalone_usage_reading_fills_a_one_message_page() {
    let limits = AssemblyLimits {
        message_limit: 1,
        ..ROOMY
    };
    let items = vec![user_item("u1", 1, "q"), usage_item("s2", 2)];

    let (outcome, _) = assemble_pages(limits, AssemblyGoal::NewestMessages, vec![items]);

    let AssemblyOutcome::Assembled(page) = outcome else {
        panic!("the usage reading alone is one whole message: {outcome:?}");
    };
    assert_eq!(ids(&page.messages), vec![vec!["s2"]]);
    assert_eq!(page.oldest_sent_place, Some(2));
}

/// The byte-cut variants: a standalone usage reading that fits the byte limit is sent even when
/// the item that decides it (a user message, or another usage reading at the end of history)
/// would cross the limit.
#[test]
fn a_standalone_usage_reading_that_fits_the_byte_limit_is_sent_before_the_cut() {
    let usage_bytes = usage_item("s2", 2).byte_len() as u64;
    let limits = AssemblyLimits {
        message_limit: 10,
        byte_limit: usage_bytes,
    };
    // A user item past the limit is held for the copy; a usage reading past it is counted but
    // not held, and the copy is told to read it again from the source.
    let cases = [
        (user_item("u1", 1, "question"), vec!["u1"], false),
        (usage_item("s1", 1), vec![], true),
    ];
    for (older, held_for_copy, cut_short) in cases {
        let (outcome, _) = assemble_pages(
            limits,
            AssemblyGoal::NewestMessages,
            vec![vec![older, usage_item("s2", 2)]],
        );

        let AssemblyOutcome::Assembled(page) = outcome else {
            panic!("the newest usage reading fits alone: {outcome:?}");
        };
        assert_eq!(ids(&page.messages), vec![vec!["s2"]]);
        assert_eq!(page.bytes, usage_bytes);
        let unsent: Vec<&str> = page
            .unsent_newest_first
            .iter()
            .map(|item| item.view.id.as_str())
            .collect();
        assert_eq!(unsent, held_for_copy);
        assert_eq!(page.unsent_cut_short, cut_short);
    }
}

/// Items per source read, as the Gateway asks them.
const READ_ITEMS: usize = 64;

/// What one assembly over a long usage run answered, and the most item bytes it held at once.
struct HeldRun {
    outcome: AssemblyOutcome,
    peak_held: u64,
    largest_read: u64,
}

/// Feed `oldest` at place 1 under `usages` usage readings, newest first in source reads of 64
/// items as the Gateway does, until the assembler finishes.
fn usage_run_over(limits: AssemblyLimits, oldest: RawRouterItem, usages: u64) -> HeldRun {
    let mut assembler = MessageAssembler::new(limits, AssemblyGoal::NewestMessages);
    let mut items: Vec<RawRouterItem> = (2..usages + 2)
        .rev()
        .map(|place| usage_item(&format!("s{place}"), place))
        .collect();
    items.push(oldest);
    let reads: Vec<Vec<ViewedItem>> = viewed(items)
        .chunks(READ_ITEMS)
        .map(<[ViewedItem]>::to_vec)
        .collect();
    let total = reads.len();
    let (mut peak_held, mut largest_read) = (0, 0);
    for (index, read) in reads.into_iter().enumerate() {
        largest_read = largest_read.max(read.iter().map(|item| item.view.byte_len as u64).sum());
        for item in read {
            assembler.push_older(item).unwrap();
            peak_held = peak_held.max(assembler.held_bytes());
        }
        if assembler.is_finished() {
            break;
        }
        if index + 1 == total {
            assembler.history_exhausted();
        }
    }
    HeldRun {
        outcome: assembler.finish(),
        peak_held,
        largest_read,
    }
}

/// Review F06, as reproduced: a user item under 200 standalone usage readings, one message, a
/// 1,000-byte budget. The newest reading is a whole message that fits, so it is the page (`R35`:
/// only a first message that does not fit is refused), and the assembly never holds more than
/// the budget plus the source read in hand.
#[test]
fn a_user_under_a_long_usage_run_pages_the_newest_reading_that_fits() {
    let limits = AssemblyLimits {
        message_limit: 1,
        byte_limit: 1_000,
    };

    let run = usage_run_over(limits, user_item("u1", 1, "question"), 200);

    let AssemblyOutcome::Assembled(page) = run.outcome else {
        panic!("the newest reading fits alone: {:?}", run.outcome);
    };
    assert_eq!(ids(&page.messages), vec![vec!["s201"]]);
    assert!(run.peak_held <= limits.byte_limit + run.largest_read);
    // The readings held for the copy run unbroken below the page; the rest stay in the source.
    let unsent: Vec<String> = page
        .unsent_newest_first
        .iter()
        .map(|item| item.view.id.clone())
        .collect();
    let expected: Vec<String> = (201 - unsent.len()..201)
        .rev()
        .map(|place| format!("s{place}"))
        .collect();
    assert_eq!(unsent, expected);
    assert!(page.unsent_cut_short);
}

/// The same run under an assistant item: it is one group message far past the budget, refused
/// whole, and still never held past the budget plus one read.
#[test]
fn an_assistant_group_under_a_long_usage_run_is_refused_whole() {
    let limits = AssemblyLimits {
        message_limit: 1,
        byte_limit: 1_000,
    };

    let run = usage_run_over(limits, assistant_item("a1", 1, "g", 1, "answer"), 200);

    let AssemblyOutcome::MessageTooLarge { needed_bytes } = run.outcome else {
        panic!("one group past the budget is refused: {:?}", run.outcome);
    };
    assert!(needed_bytes > limits.byte_limit);
    assert!(run.peak_held <= limits.byte_limit + run.largest_read);
}

/// The default bound: a user item under more usage readings than the candidate assembly bound
/// holds pages the newest reading, holding at most the bound plus one read.
#[test]
fn a_user_under_usage_readings_past_the_candidate_bound_pages_the_newest_reading() {
    let usage_bytes = usage_item("s2", 2).byte_len() as u64;
    let limits = AssemblyLimits {
        message_limit: 1,
        byte_limit: ASSEMBLY_BYTES_CANDIDATE,
    };
    let usages = 2 * ASSEMBLY_BYTES_CANDIDATE / usage_bytes;

    let run = usage_run_over(limits, user_item("u1", 1, "question"), usages);

    let AssemblyOutcome::Assembled(page) = run.outcome else {
        panic!("the newest reading fits alone: {:?}", run.outcome);
    };
    assert_eq!(ids(&page.messages), vec![vec![format!("s{}", usages + 1)]]);
    assert!(run.peak_held <= ASSEMBLY_BYTES_CANDIDATE + run.largest_read);
}

/// Readings are let go by bytes alone, never by the message count: under a one-message limit an
/// assistant group with its usage readings is still one message, and it fits.
#[test]
fn an_assistant_group_with_its_usage_readings_is_one_message_under_a_one_message_limit() {
    let limits = AssemblyLimits {
        message_limit: 1,
        ..ROOMY
    };

    let run = usage_run_over(limits, assistant_item("a1", 1, "g", 1, "answer"), 3);

    let AssemblyOutcome::Assembled(page) = run.outcome else {
        panic!("the whole group fits: {:?}", run.outcome);
    };
    assert_eq!(ids(&page.messages), vec![vec!["a1", "s2", "s3", "s4"]]);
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
