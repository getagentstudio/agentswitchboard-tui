//! The page path at the boundaries the independent review reproduced against the signed Gateway
//! (review F01–F03): undecided usage runs at the default bound, context pages around large
//! messages, and hits from another history.

use agentstudio_gateway_contract::{
    observation_records::{OrderedRecord, TranscriptEvent},
    session_read_wire::{DecimalPosition, PageSelector, SearchHitRef},
};

use super::*;
use crate::session::message_assembler::tests::{assistant_item, raw, user_item};
use crate::session::recorded_source::{FixtureSessionSource, fixture_target};

fn usage_item(place: u64) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"s{place}","turn":"t","order":"{place}","firstSeenAtMs":1700000000000,"body":{{"kind":"session","body":{{"kind":"usage","reading":{{"scope":"turn","metric":{{"kind":"inputTokens"}},"amount":{{"kind":"count","value":"420"}}}}}}}}}}"#
    ))
}

fn service(items: Vec<RawRouterItem>) -> PageService<Arc<FixtureSessionSource>> {
    let records = items
        .into_iter()
        .zip(1_u64..)
        .map(|(item, sequence)| OrderedRecord {
            sequence,
            event: TranscriptEvent::SessionItem { item },
        })
        .collect();
    PageService::new(
        Arc::new(Arc::new(FixtureSessionSource::from_records(1, records))),
        ReadLimits::CANDIDATE,
    )
}

fn read(
    service: &PageService<Arc<FixtureSessionSource>>,
    selector: PageSelector,
    message_limit: u32,
) -> ReadPageReply {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let arguments = ReadPageArguments {
        target: fixture_target(),
        selector,
        message_limit,
        max_bytes: 4_194_304,
    };
    runtime
        .block_on(service.read_page(arguments, CancellationToken::new()))
        .unwrap()
}

fn page_ids(reply: &ReadPageReply) -> Vec<Vec<String>> {
    let ReadPageReply::Ok { page, .. } = reply else {
        panic!("expected a page, got {reply:?}");
    };
    page.messages
        .iter()
        .map(|group| {
            group
                .items
                .iter()
                .map(|item| ViewedItem::read(item.clone()).unwrap().view.id)
                .collect()
        })
        .collect()
}

fn read_with(
    service: &PageService<Arc<FixtureSessionSource>>,
    selector: PageSelector,
    message_limit: u32,
    max_bytes: u32,
) -> ReadPageReply {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let arguments = ReadPageArguments {
        target: fixture_target(),
        selector,
        message_limit,
        max_bytes,
    };
    runtime
        .block_on(service.read_page(arguments, CancellationToken::new()))
        .unwrap()
}

/// `oldest` at place 1 under `usages` schema-valid usage readings.
fn under_usage_run(oldest: RawRouterItem, usages: u64) -> PageService<Arc<FixtureSessionSource>> {
    let mut items = vec![oldest];
    items.extend((2..usages + 2).map(usage_item));
    service(items)
}

/// Review F06, as reproduced against the signed Gateway: a user item under 200 standalone usage
/// readings, one message, a 1,000-byte budget. The newest reading is a whole message that fits,
/// so it is the page (`R35`), the copy never holds more than about the budget, and paging on
/// visits every reading and then the user item, with nothing skipped where readings were let go.
#[test]
fn a_user_under_a_long_usage_run_pages_every_reading_one_at_a_time() {
    let service = under_usage_run(user_item("u1", 1, "the oldest question"), 200);

    let newest = read_with(&service, PageSelector::Newest, 1, 1_000);

    assert_eq!(page_ids(&newest), vec![vec!["s201"]]);
    let mut visited = vec!["s201".to_owned()];
    let ReadPageReply::Ok { mut page, .. } = newest else {
        panic!("expected a page");
    };
    while let PageEdge::More { from } = page.older.clone() {
        let reply = read_with(
            &service,
            PageSelector::OlderThan {
                pin_id: page.pin_id.clone(),
                before: from,
            },
            1,
            1_000,
        );
        visited.extend(page_ids(&reply).into_iter().flatten());
        let ReadPageReply::Ok { page: next, .. } = reply else {
            panic!("expected an older page");
        };
        page = next;
    }
    let mut want: Vec<String> = (2..=201).rev().map(|place| format!("s{place}")).collect();
    want.push("u1".to_owned());
    assert_eq!(visited, want);
    assert!(
        service.counters().copy_bytes_peak <= 2 * 1_000 + 64 * usage_item(2).byte_len() as u64,
        "the copy held {} bytes",
        service.counters().copy_bytes_peak
    );
}

/// The same run under an assistant item is one group message far past the budget: refused whole,
/// with the copy still bounded.
#[test]
fn an_assistant_group_under_a_long_usage_run_is_refused_whole_within_the_bound() {
    let service = under_usage_run(assistant_item("a1", 1, "g", 1, "answer"), 200);

    let reply = read_with(&service, PageSelector::Newest, 1, 1_000);

    let ReadPageReply::MessageTooLarge { needed_bytes, .. } = reply else {
        panic!("one group past the budget is refused: {reply:?}");
    };
    assert!(needed_bytes > 1_000);
    assert!(service.counters().copy_bytes_peak <= 2 * 1_000 + 64 * usage_item(2).byte_len() as u64);
}

/// The reviewer's default-bound case: a user item under 20,000 standalone usage readings, one
/// message, the default 4 MiB request. The newest reading is the page, and tracked item bytes stay
/// strictly below the 4 MiB assembly bound while the whole run is read through.
#[test]
fn twenty_thousand_usage_readings_page_the_newest_below_the_assembly_bound() {
    let service = under_usage_run(user_item("u1", 1, "the oldest question"), 20_000);

    let reply = read_with(&service, PageSelector::Newest, 1, 4_194_304);

    assert_eq!(page_ids(&reply), vec![vec!["s20001"]]);
    let peak = service.counters().copy_bytes_peak;
    assert!(
        peak < ASSEMBLY_BYTES_CANDIDATE,
        "the copy held {peak} bytes"
    );
}

/// Review F02, as reproduced: seven 389,277-byte messages, context around `u4` at the default
/// budget. The page holds `u4` with the neighbours that fit, and its edges say more lies past.
#[test]
fn a_context_page_around_large_messages_holds_its_hit() {
    let prefix = user_item("u1", 1, "").byte_len();
    let items = (1..=7)
        .map(|place| user_item(&format!("u{place}"), place, &"a".repeat(389_277 - prefix)))
        .collect();
    let service = service(items);
    let hit = SearchHitRef {
        history_id: "history-1".into(),
        item_id: "u4".into(),
        place: DecimalPosition(4),
        revision: DecimalPosition(4),
    };

    let reply = read(&service, PageSelector::Around { hit }, 7);

    assert_eq!(page_ids(&reply), vec![vec!["u3"], vec!["u4"], vec!["u5"]]);
    let ReadPageReply::Ok { page, .. } = reply else {
        panic!("expected a page");
    };
    assert_eq!(
        page.older,
        PageEdge::More {
            from: DecimalPosition(3)
        }
    );
    assert_eq!(
        page.newer,
        PageEdge::More {
            from: DecimalPosition(5)
        }
    );
}

/// Review F03, as reproduced: a hit from a retired history whose item id exists in the current
/// one expires through `NewestThroughHit`, as it does through `Around`; the current history's hit
/// opens with its depth.
#[test]
fn a_hit_from_another_history_expires_instead_of_opening() {
    let items = (1..=7)
        .map(|place| user_item(&format!("u{place}"), place, "message"))
        .collect();
    let service = service(items);
    let hit = |history: &str| SearchHitRef {
        history_id: history.into(),
        item_id: "u4".into(),
        place: DecimalPosition(4),
        revision: DecimalPosition(4),
    };

    let retired = read(
        &service,
        PageSelector::NewestThroughHit {
            hit: hit("history-retired"),
        },
        600,
    );
    let current = read(
        &service,
        PageSelector::NewestThroughHit {
            hit: hit("history-1"),
        },
        600,
    );

    assert!(
        matches!(retired, ReadPageReply::HitExpired { .. }),
        "{retired:?}"
    );
    let ReadPageReply::Ok { page, .. } = current else {
        panic!("the current history's hit opens: {current:?}");
    };
    assert_eq!(page.hit_depth, Some(4));
}

#[test]
fn newest_assembles_nine_hundred_kib_but_never_splits_a_group_to_fit() {
    let budget = 1280 * 1024;
    assert!(u64::from(budget) <= ReadLimits::CANDIDATE.page_bytes);
    for count in [30, 50] {
        let text = "a".repeat(30 * 1024);
        let messages = (1..=count)
            .map(|n| assistant_item(&format!("a{n}"), n, "group", 1, &text))
            .collect();
        let result = read_with(&service(messages), PageSelector::Newest, 60, budget);
        if count == 30 {
            let ReadPageReply::Ok { page, .. } = result else {
                panic!("whole group refused")
            };
            assert_eq!(page.messages.len(), 1);
            assert_eq!(page.messages[0].items.len(), 30);
        } else {
            assert!(
                matches!(result,ReadPageReply::MessageTooLarge{needed_bytes,limit_bytes,..} if needed_bytes>limit_bytes)
            );
        }
    }
}
