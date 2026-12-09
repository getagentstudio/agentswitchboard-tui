//! Hegel campaigns for whole-message assembly (`M14`, `R16`, `R21`): generated histories of user
//! messages, multi-item assistant groups and usage readings at sparse places and varied sizes,
//! checked against a membership ledger built independently of the assembler.

use hegel::generators as gs;

use super::tests::{assistant_item, raw, user_item};
use super::*;
use crate::session::{router_item_view::ViewedItem, seeded_campaign::run_seeded_campaign};

/// One generated item and the message the ledger says it belongs to.
#[derive(Clone, Debug)]
struct LedgerItem {
    item: RawRouterItem,
    place: u64,
    message: usize,
    is_usage: bool,
}

/// A generated history, oldest first, with each whole message's places and bytes.
#[derive(Debug)]
struct History {
    items: Vec<LedgerItem>,
    /// Messages oldest first: each is a contiguous run of places.
    messages: Vec<(Vec<u64>, u64)>,
}

fn usage_item(id: &str, order: u64) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"session","body":{{"kind":"usage","reading":{{}}}}}}}}"#
    ))
}

/// A usage reading joins the assistant group directly older than it; with a user message (or
/// nothing) older, it is a message of its own. Entries are a user message, an assistant group,
/// one usage reading, or a burst of usage readings long enough to press on the byte limit.
fn draw_history(case: &hegel::TestCase) -> History {
    let entries = case.draw(gs::integers::<usize>().max_value(24));
    let mut items: Vec<LedgerItem> = Vec::new();
    let mut messages: Vec<(Vec<u64>, u64)> = Vec::new();
    let mut older_assistant: Option<usize> = None;
    let mut place = 0_u64;
    for _ in 0..entries {
        let kind = case.draw(gs::integers::<u8>().max_value(3));
        let parts = match kind {
            1 => case.draw(gs::integers::<usize>().min_value(1).max_value(4)),
            3 => case.draw(gs::integers::<usize>().min_value(1).max_value(40)),
            _ => 1,
        };
        let group_message = messages.len();
        let mut group_start = 0;
        for part in 0..parts {
            place += case.draw(gs::integers::<u64>().min_value(1).max_value(3));
            let text = "x".repeat(case.draw(gs::integers::<usize>().max_value(600)));
            let (item, message, is_usage) = match kind {
                0 => {
                    older_assistant = None;
                    (
                        user_item(&format!("u{place}"), place, &text),
                        messages.len(),
                        false,
                    )
                }
                1 => {
                    if part == 0 {
                        group_start = place;
                    }
                    older_assistant = Some(group_message);
                    let group = format!("g{group_message}");
                    let id = format!("a{place}");
                    (
                        assistant_item(&id, place, &group, group_start, &text),
                        group_message,
                        false,
                    )
                }
                _ => {
                    let owner = older_assistant.unwrap_or(messages.len());
                    (usage_item(&format!("s{place}"), place), owner, true)
                }
            };
            let bytes = item.byte_len() as u64;
            if message == messages.len() {
                messages.push((Vec::new(), 0));
            }
            if let Some((places, total)) = messages.get_mut(message) {
                places.push(place);
                *total += bytes;
            }
            items.push(LedgerItem {
                item,
                place,
                message,
                is_usage,
            });
        }
    }
    History { items, messages }
}

/// Feed source pages (newest page first, each oldest first) into one assembly.
fn assemble(
    limits: AssemblyLimits,
    goal: AssemblyGoal,
    pages: &[Vec<RawRouterItem>],
) -> AssemblyOutcome {
    let mut assembler = MessageAssembler::new(limits, goal);
    for (index, page) in pages.iter().enumerate() {
        for item in page.iter().rev() {
            let viewed = ViewedItem::read(item.clone()).unwrap();
            assembler.push_older(viewed).unwrap();
        }
        if assembler.is_finished() {
            break;
        }
        if index + 1 == pages.len() {
            assembler.history_exhausted();
        } else {
            assembler.source_read_ended();
        }
    }
    if pages.is_empty() {
        assembler.history_exhausted();
    }
    assembler.finish()
}

fn place_of(item: &RawRouterItem) -> u64 {
    ViewedItem::read(item.clone()).unwrap().view.order
}

/// Whether the run of usage readings directly below `cut` is still undecided, and larger than
/// the byte limit, at the end of some source read (review F01: the assembly bound). Reads are
/// `read_items` items each, newest first from `before`; the item below the run, or the end of
/// history, decides the run, and a run decided within the read that crossed the limit settles.
fn undecided_run_past_limit(
    history: &History,
    before: u64,
    cut: u64,
    read_items: usize,
    limits: AssemblyLimits,
) -> bool {
    let below: Vec<&LedgerItem> = history
        .items
        .iter()
        .rev()
        .filter(|item| item.place < before)
        .collect();
    let start = below
        .iter()
        .position(|item| item.place < cut)
        .unwrap_or(below.len());
    let mut run_bytes = 0;
    for (index, item) in below.iter().enumerate().skip(start) {
        if !item.is_usage {
            return false;
        }
        run_bytes += item.item.byte_len() as u64;
        let read_ends_here = (index + 1) % read_items == 0 && index + 1 < below.len();
        if read_ends_here && run_bytes > limits.byte_limit {
            return true;
        }
    }
    false
}

/// The largest newest run of whole messages below `before` within both limits, ending before a
/// usage run still undecided past the byte limit at a read's end. Also says whether such a run
/// ended it.
fn expected_page(
    history: &History,
    before: u64,
    read_items: usize,
    limits: AssemblyLimits,
) -> (Vec<usize>, bool) {
    let mut taken = Vec::new();
    let mut bytes = 0;
    let mut cut = before;
    let mut ended_by_run = false;
    for (index, (places, size)) in history.messages.iter().enumerate().rev() {
        if places.iter().any(|place| *place >= before) {
            continue;
        }
        if u32::try_from(taken.len() + 1).unwrap() > limits.message_limit {
            break;
        }
        if undecided_run_past_limit(history, before, cut, read_items, limits) {
            ended_by_run = true;
            break;
        }
        if bytes + size > limits.byte_limit {
            break;
        }
        bytes += size;
        taken.push(index);
        cut = places.first().copied().unwrap_or(cut);
    }
    taken.reverse();
    (taken, ended_by_run)
}

const PAGING_REACH: [&str; 8] = [
    "page cut by the message limit",
    "page cut by the byte limit",
    "page reached the oldest message",
    "first message too large refused whole",
    "usage joined the assistant group older than it",
    "usage stood alone as its own message",
    "a message spanned two source reads",
    "a usage run past the byte limit ended the page before it",
];

/// Paging older from each page boundary sends exactly the greedy run of whole messages within
/// the message and byte limits, refuses (whole, with nothing sent) only a first message larger
/// than the byte limit, and, when nothing is refused, visits every item exactly once.
#[test]
fn paging_any_history_sends_the_newest_whole_messages_that_fit_and_loses_nothing() {
    run_seeded_campaign("assembler paging", &PAGING_REACH, 250, |case, reach| {
        let history = draw_history(case);
        let largest = history
            .messages
            .iter()
            .map(|(_, bytes)| *bytes)
            .max()
            .unwrap_or(1);
        let byte_limit = if case.draw(gs::booleans()) {
            ASSEMBLY_BYTES_CANDIDATE
        } else {
            case.draw(gs::integers::<u64>().min_value(1).max_value(largest * 3))
        };
        let limits = AssemblyLimits {
            message_limit: case.draw(gs::integers::<u32>().min_value(1).max_value(8)),
            byte_limit,
        };
        let page_items = case.draw(gs::integers::<usize>().min_value(1).max_value(6));
        let mut seen: Vec<u64> = Vec::new();
        let mut before = u64::MAX;
        let mut spanned = false;
        let refused = loop {
            let older: Vec<&LedgerItem> = history
                .items
                .iter()
                .filter(|item| item.place < before)
                .collect();
            if older.is_empty() {
                break false;
            }
            let pages: Vec<Vec<RawRouterItem>> = older
                .rchunks(page_items)
                .map(|chunk| chunk.iter().map(|item| item.item.clone()).collect())
                .collect();
            let (expected, ended_by_run) = expected_page(&history, before, page_items, limits);
            match assemble(limits, AssemblyGoal::NewestMessages, &pages) {
                AssemblyOutcome::MessageTooLarge { needed_bytes } => {
                    assert!(
                        expected.is_empty(),
                        "refused a page that fits: {expected:?}"
                    );
                    assert!(needed_bytes > limits.byte_limit);
                    if ended_by_run {
                        reach.mark("a usage run past the byte limit ended the page before it");
                    }
                    break true;
                }
                AssemblyOutcome::Assembled(page) => {
                    let got: Vec<Vec<u64>> = page
                        .messages
                        .iter()
                        .map(|message| message.iter().map(place_of).collect())
                        .collect();
                    let want: Vec<Vec<u64>> = expected
                        .iter()
                        .filter_map(|index| history.messages.get(*index))
                        .map(|(places, _)| places.clone())
                        .collect();
                    assert_eq!(got, want, "page below {before} with {limits:?}");
                    assert!(page.bytes <= limits.byte_limit);
                    if ended_by_run {
                        reach.mark("a usage run past the byte limit ended the page before it");
                    }
                    // Usage reach is credited only from an assembled message that passed the
                    // exact membership check above, never from history the read did not reach.
                    for message in &got {
                        let has_usage = message.iter().any(|place| {
                            history
                                .items
                                .iter()
                                .any(|item| item.place == *place && item.is_usage)
                        });
                        if has_usage {
                            reach.mark(if message.len() == 1 {
                                "usage stood alone as its own message"
                            } else {
                                "usage joined the assistant group older than it"
                            });
                        }
                    }
                    let first_index = older.len().saturating_sub(1);
                    for places in &want {
                        let reads = |place: &u64| {
                            let at = older.iter().position(|item| item.place == *place);
                            at.map(|at| (first_index - at) / page_items)
                        };
                        spanned |= places.first().map(reads) != places.last().map(reads);
                    }
                    seen.extend(got.iter().flatten());
                    before = page.oldest_sent_place.unwrap();
                    let more = history.items.iter().any(|item| item.place < before);
                    if more && got.len() == limits.message_limit as usize {
                        reach.mark("page cut by the message limit");
                    } else if more {
                        reach.mark("page cut by the byte limit");
                    }
                }
                other => panic!("a newest-messages read never ends {other:?}"),
            }
        };
        if !refused {
            seen.sort_unstable();
            let all: Vec<u64> = history.items.iter().map(|item| item.place).collect();
            assert_eq!(seen, all, "paging must visit every item exactly once");
            if !all.is_empty() {
                reach.mark("page reached the oldest message");
            }
        } else {
            reach.mark("first message too large refused whole");
        }
        if spanned {
            reach.mark("a message spanned two source reads");
        }
    });
}

const THROUGH_REACH: [&str; 4] = [
    "hit assembled with its depth",
    "hit deeper than the message limit refused",
    "hit beyond the byte limit refused whole",
    "missing hit reported",
];

/// A read through a hit sends every whole message from the newest down to the hit's message
/// and reports its depth, or refuses: too deep when the hit's message lies past the message
/// limit, too large when those messages exceed the byte limit, missing when the item is gone.
/// Usage readings are never search hits, so they are not drawn as hits here.
#[test]
fn a_read_through_a_hit_reaches_it_with_its_depth_or_refuses_exactly() {
    run_seeded_campaign(
        "assembler through-hit",
        &THROUGH_REACH,
        250,
        |case, reach| {
            let history = draw_history(case);
            let candidates: Vec<&LedgerItem> =
                history.items.iter().filter(|item| !item.is_usage).collect();
            let missing = candidates.is_empty() || case.draw(gs::weighted_booleans(0.1));
            let hit = (!missing).then(|| {
                let at = case.draw(gs::integers::<usize>().max_value(candidates.len() - 1));
                candidates.get(at).copied()
            });
            let hit = hit.flatten();
            let largest = history
                .messages
                .iter()
                .map(|(_, bytes)| *bytes)
                .max()
                .unwrap_or(1);
            let limits = AssemblyLimits {
                message_limit: case.draw(gs::integers::<u32>().min_value(1).max_value(10)),
                byte_limit: case.draw(gs::integers::<u64>().min_value(1).max_value(largest * 6)),
            };
            let item_id = hit.map_or_else(
                || "gone".to_owned(),
                |item| ViewedItem::read(item.item.clone()).unwrap().view.id,
            );
            let page_items = case.draw(gs::integers::<usize>().min_value(1).max_value(6));
            let all: Vec<RawRouterItem> =
                history.items.iter().map(|item| item.item.clone()).collect();
            let pages: Vec<Vec<RawRouterItem>> = all
                .rchunks(page_items)
                .map(<[RawRouterItem]>::to_vec)
                .collect();
            let outcome = assemble(limits, AssemblyGoal::ThroughItem { item_id }, &pages);

            let Some(hit) = hit else {
                assert!(
                    matches!(
                        outcome,
                        AssemblyOutcome::HitMissing
                            | AssemblyOutcome::HitTooDeep
                            | AssemblyOutcome::MessageTooLarge { .. }
                    ),
                    "a missing hit never assembles: {outcome:?}"
                );
                if outcome == AssemblyOutcome::HitMissing {
                    reach.mark("missing hit reported");
                }
                return;
            };
            let newest_first: Vec<&(Vec<u64>, u64)> = history.messages.iter().rev().collect();
            let depth = history.messages.len() - hit.message;
            let through_bytes: u64 = newest_first
                .iter()
                .take(depth)
                .map(|(_, bytes)| *bytes)
                .sum();
            let within_count = depth <= limits.message_limit as usize;
            match (&outcome, within_count, through_bytes <= limits.byte_limit) {
                (AssemblyOutcome::Assembled(page), true, true) => {
                    assert_eq!(page.hit_depth, u32::try_from(depth).ok());
                    assert_eq!(page.messages.len(), depth);
                    let oldest = page.messages.first().and_then(|message| message.first());
                    let hit_message_start = history.messages.get(hit.message).map(|(p, _)| p[0]);
                    assert_eq!(oldest.map(place_of), hit_message_start);
                    reach.mark("hit assembled with its depth");
                }
                (AssemblyOutcome::MessageTooLarge { needed_bytes }, true, false) => {
                    assert!(*needed_bytes > limits.byte_limit);
                    reach.mark("hit beyond the byte limit refused whole");
                }
                (AssemblyOutcome::HitTooDeep, false, _) => {
                    reach.mark("hit deeper than the message limit refused");
                }
                // Past the message limit and over the byte limit, whichever bound the read crosses
                // first decides the refusal; both are honest.
                (AssemblyOutcome::MessageTooLarge { needed_bytes }, false, _) => {
                    assert!(*needed_bytes > limits.byte_limit);
                }
                (other, within_count, fits) => panic!(
                    "hit at depth {depth} (within count {within_count}, fits {fits}) gave {other:?}"
                ),
            }
        },
    );
}

/// A source item at or above the place of an item already read is refused at that item,
/// whatever came before it.
#[test]
fn an_item_that_does_not_descend_is_refused_at_the_first_offender() {
    run_seeded_campaign(
        "assembler order",
        &["out-of-order item refused"],
        150,
        |case, reach| {
            let places: Vec<u64> = case.draw(
                gs::vecs(gs::integers::<u64>().min_value(1).max_value(40))
                    .min_size(2)
                    .max_size(12),
            );
            let offender = places
                .windows(2)
                .position(|pair| pair.get(1) >= pair.first())
                .map(|index| index + 1);
            case.assume(offender.is_some());
            let mut assembler = MessageAssembler::new(
                AssemblyLimits {
                    message_limit: 200,
                    byte_limit: ASSEMBLY_BYTES_CANDIDATE,
                },
                AssemblyGoal::NewestMessages,
            );
            let first_refused = places.iter().enumerate().find_map(|(index, place)| {
                let item = ViewedItem::read(user_item(&format!("u{index}"), *place, "q")).unwrap();
                match assembler.push_older(item) {
                    Ok(_) => None,
                    Err(refusal) => Some((index, refusal)),
                }
            });
            assert_eq!(
                first_refused,
                offender.map(|index| (index, ItemsOutOfOrder))
            );
            reach.mark("out-of-order item refused");
        },
    );
}
