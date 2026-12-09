//! Hegel campaign for the one page path (`M14`, `R21`, `R34`-`R36`) over the scripted source:
//! generated histories with revisions saved before the pin and live revisions after it, paged
//! newest then older under one pin until exhausted, checked against a ledger of what each item's
//! body must be on the page that carries it.

use std::collections::BTreeMap;

use agentstudio_gateway_contract::{
    observation_records::{OrderedRecord, TranscriptEvent},
    session_read_wire::{DecimalPosition, PageSelector},
};
use hegel::generators as gs;
use serde_json::value::RawValue;

use super::*;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use crate::session::{
    message_assembler::tests::{assistant_item, user_item},
    seeded_campaign::run_seeded_campaign,
};

/// One item of a generated history: its message and every body it was saved with.
struct LedgerEntry {
    place: u64,
    message: usize,
    build: Box<dyn Fn(&str) -> RawRouterItem>,
}

const REACH: [&str; 8] = [
    "dirty range restarted under a fresh pin",
    "newest page under a fresh pin",
    "older page continued under the same pin",
    "older page read the source past the copy",
    "revision saved before the pin paged",
    "live revision after the pin reached its older page",
    "page cut by the message limit",
    "history exhausted under the pin",
];

fn draw_entries(case: &hegel::TestCase) -> Vec<LedgerEntry> {
    // Long histories pass one 64-item source read, so older pages also read the source.
    let messages = if case.draw(gs::weighted_booleans(0.3)) {
        case.draw(gs::integers::<usize>().min_value(45).max_value(70))
    } else {
        case.draw(gs::integers::<usize>().min_value(1).max_value(16))
    };
    let mut entries = Vec::new();
    let mut place = 0_u64;
    for message in 0..messages {
        let parts = if case.draw(gs::booleans()) {
            1
        } else {
            case.draw(gs::integers::<usize>().min_value(1).max_value(3))
        };
        let user = parts == 1 && case.draw(gs::booleans());
        let mut start = 0;
        for part in 0..parts {
            place += case.draw(gs::integers::<u64>().min_value(1).max_value(2));
            let at = place;
            if part == 0 {
                start = at;
            }
            let build: Box<dyn Fn(&str) -> RawRouterItem> = if user {
                Box::new(move |text| user_item(&format!("u{at}"), at, text))
            } else {
                let group = format!("g{message}");
                Box::new(move |text| assistant_item(&format!("a{at}"), at, &group, start, text))
            };
            entries.push(LedgerEntry {
                place,
                message,
                build,
            });
        }
    }
    entries
}

fn item_id(item: &RawRouterItem) -> (u64, String) {
    let viewed = ViewedItem::read(item.clone()).unwrap();
    (viewed.view.order, viewed.view.id)
}

/// From the adversarial review: an older item too large for the page, met on a later source
/// read, ends the page after the whole messages that already fit; only a page that would start
/// with it is refused.
#[test]
fn an_older_item_too_large_for_the_page_ends_it_after_the_messages_that_fit() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let items = [
        user_item("u1", 1, &"z".repeat(3_000)),
        user_item("u2", 2, "two"),
        user_item("u3", 3, "three"),
    ];
    let records = items
        .into_iter()
        .zip(101_u64..)
        .map(|(item, sequence)| OrderedRecord {
            sequence,
            event: TranscriptEvent::SessionItem { item },
        })
        .collect();
    let source = Arc::new(FixtureSessionSource::from_records(1, records));
    let service = PageService::new(Arc::new(source), ReadLimits::CANDIDATE);
    let read = |selector: PageSelector| {
        let arguments = ReadPageArguments {
            target: fixture_target(),
            selector,
            message_limit: 10,
            max_bytes: 1_000,
        };
        runtime
            .block_on(service.read_page(arguments, CancellationToken::new()))
            .unwrap()
    };

    let newest = read(PageSelector::Newest);

    let ReadPageReply::Ok { page, .. } = newest else {
        panic!("the two small messages fit: {newest:?}");
    };
    let places: Vec<Vec<u64>> = page
        .messages
        .iter()
        .map(|group| group.items.iter().map(|item| item_id(item).0).collect())
        .collect();
    assert_eq!(places, vec![vec![2], vec![3]]);
    assert_eq!(
        page.older,
        PageEdge::More {
            from: DecimalPosition(2)
        }
    );
    let older = read(PageSelector::OlderThan {
        pin_id: page.pin_id,
        before: DecimalPosition(2),
    });
    assert!(
        matches!(older, ReadPageReply::MessageTooLarge { .. }),
        "{older:?}"
    );
}

/// Paging newest then older under one pin sends whole messages within the limit, visits every
/// item once, and shows each item with its latest body saved at or before the pin, unless a
/// live revision after the pin changed it while it was not yet loaded: then the live body.
#[test]
fn paging_under_one_pin_shows_each_item_as_of_the_pin_or_its_unloaded_live_change() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    run_seeded_campaign("page service paging", &REACH, 150, |case, reach| {
        let entries = draw_entries(case);
        let mut expected: BTreeMap<u64, String> = BTreeMap::new();
        let mut records = Vec::new();
        let mut sequence = 100_u64;
        let mut revised_before_pin = Vec::new();
        for entry in &entries {
            let item = (entry.build)("saved v1");
            expected.insert(entry.place, item.as_str().to_owned());
            sequence += 1;
            records.push(OrderedRecord {
                sequence,
                event: TranscriptEvent::SessionItem { item },
            });
        }
        let saved_revisions =
            case.draw(gs::vecs(gs::integers::<usize>().max_value(entries.len() - 1)).max_size(4));
        for at in saved_revisions {
            let entry = entries.get(at).unwrap();
            sequence += 1;
            let item = (entry.build)(&format!("saved v{sequence}"));
            expected.insert(entry.place, item.as_str().to_owned());
            revised_before_pin.push(entry.place);
            records.push(OrderedRecord {
                sequence,
                event: TranscriptEvent::SessionItem { item },
            });
        }
        // Generated bounds: a small per-session bound trims the overread so later pages re-read
        // the source. The change bound stays above the at most four live revisions (a dirty
        // range is its own contract), and the byte budget above any one generated message.
        let session_bytes = case.draw(gs::integers::<u64>().min_value(500).max_value(64 * 1024));
        let limits = CopyLimits {
            session_bytes,
            global_bytes: case.draw(
                gs::integers::<u64>()
                    .min_value(session_bytes)
                    .max_value(session_bytes * 4),
            ),
            unloaded_changes: case.draw(gs::integers::<u64>().min_value(4).max_value(64)),
            unloaded_change_bytes: 512 * 1024,
        };
        let max_bytes = case.draw(
            gs::integers::<u32>()
                .min_value(2_048)
                .max_value(4 * 1024 * 1024),
        );
        let source = Arc::new(FixtureSessionSource::from_records(1, records));
        let service = PageService::new(
            Arc::new(source.clone()),
            ReadLimits {
                copy: limits,
                ..ReadLimits::CANDIDATE
            },
        );
        let target = fixture_target();
        let read = |selector: PageSelector, message_limit: u32| {
            let arguments = ReadPageArguments {
                target: target.clone(),
                selector,
                message_limit,
                max_bytes,
            };
            runtime
                .block_on(service.read_page(arguments, CancellationToken::new()))
                .unwrap()
        };
        let page_of = |reply: ReadPageReply| match reply {
            ReadPageReply::Ok { page, .. } => page,
            other => panic!("an ordinary history pages without refusal: {other:?}"),
        };

        let newest_limit = case.draw(gs::integers::<u32>().min_value(1).max_value(6));
        let newest = page_of(read(PageSelector::Newest, newest_limit));
        let mut pages = vec![newest];
        reach.mark("newest page under a fresh pin");
        let loaded_oldest = pages[0]
            .messages
            .first()
            .and_then(|group| group.items.first())
            .map(|item| item_id(item).0);

        // Live revisions after the pin, fed to the copy the way the observation tap feeds it.
        let live_revisions =
            case.draw(gs::vecs(gs::integers::<usize>().max_value(entries.len() - 1)).max_size(4));
        let mut revised_live = Vec::new();
        let mut latest = expected.clone();
        for at in live_revisions {
            let entry = entries.get(at).unwrap();
            let item = (entry.build)(&format!("live {at}"));
            let raw = RawValue::from_string(item.as_str().to_owned()).unwrap();
            let cursor = source.append_session_item(1, raw).unwrap();
            service.cache().apply_live(&target, cursor.sequence, &item);
            latest.insert(entry.place, item.as_str().to_owned());
            if loaded_oldest.is_some_and(|oldest| entry.place < oldest) {
                expected.insert(entry.place, item.as_str().to_owned());
                revised_live.push(entry.place);
            }
        }

        let older_limit = case.draw(gs::integers::<u32>().min_value(1).max_value(6));
        let mut restarted = false;
        loop {
            let last = pages.last().unwrap();
            let PageEdge::More { from } = last.older.clone() else {
                break;
            };
            let reply = read(
                PageSelector::OlderThan {
                    pin_id: last.pin_id.clone(),
                    before: from,
                },
                older_limit,
            );
            // A copy pushed past its bounds retires the pin; the reader starts again under a
            // fresh cut, whose pages then show every item's latest body. Once is all it takes:
            // nothing changes after the restart.
            if let ReadPageReply::StartAgain { reason, .. } = &reply {
                assert_eq!(*reason, StartAgainReason::RangeDirty);
                assert!(
                    !restarted,
                    "a fresh cut with no later change never goes dirty"
                );
                assert!(service.counters().dirty_ranges_marked_total >= 1);
                restarted = true;
                expected = latest.clone();
                pages = vec![page_of(read(PageSelector::Newest, newest_limit))];
                reach.mark("dirty range restarted under a fresh pin");
                continue;
            }
            let page = page_of(reply);
            assert_eq!(
                page.pin_id, pages[0].pin_id,
                "older pages stay under the newest page's pin"
            );
            assert_eq!(page.as_of, pages[0].as_of);
            reach.mark("older page continued under the same pin");
            pages.push(page);
        }
        let (source_reads, _) = source.read_counts();

        let mut seen = Vec::new();
        for (index, page) in pages.iter().enumerate() {
            let limit = if index == 0 {
                newest_limit
            } else {
                older_limit
            };
            assert!(page.messages.len() <= limit as usize);
            let more = !matches!(page.older, PageEdge::Exhausted);
            if more && page.messages.len() == limit as usize {
                reach.mark("page cut by the message limit");
            }
            for group in &page.messages {
                let owners: Vec<usize> = group
                    .items
                    .iter()
                    .map(|item| {
                        let place = item_id(item).0;
                        entries
                            .iter()
                            .find(|entry| entry.place == place)
                            .unwrap()
                            .message
                    })
                    .collect();
                let owner = owners.first().copied().unwrap();
                assert!(
                    owners.iter().all(|other| *other == owner),
                    "a message mixes two"
                );
                let whole = entries
                    .iter()
                    .filter(|entry| entry.message == owner)
                    .count();
                assert_eq!(group.items.len(), whole, "message {owner} was cut");
                for item in &group.items {
                    let place = item_id(item).0;
                    assert_eq!(
                        Some(item.as_str()),
                        expected.get(&place).map(String::as_str)
                    );
                    if index > 0 && !restarted && revised_live.contains(&place) {
                        reach.mark("live revision after the pin reached its older page");
                    }
                    if revised_before_pin.contains(&place) {
                        reach.mark("revision saved before the pin paged");
                    }
                    seen.push(place);
                }
            }
        }
        seen.sort_unstable();
        let all: Vec<u64> = entries.iter().map(|entry| entry.place).collect();
        assert_eq!(seen, all, "paging visits every item exactly once");
        reach.mark("history exhausted under the pin");
        if source_reads > 1 && pages.len() > 1 {
            reach.mark("older page read the source past the copy");
        }
    });
}
