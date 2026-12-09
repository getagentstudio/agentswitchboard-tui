//! The page path at the boundaries the independent review reproduced against the signed Gateway
//! (review F01–F03): undecided usage runs at the default bound, context pages around large
//! messages, and hits from another history.

use agentstudio_gateway_contract::{
    observation_records::{OrderedRecord, TranscriptEvent},
    session_read_wire::{DecimalPosition, PageSelector, SearchHitRef},
};

use super::*;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use crate::session::message_assembler::tests::{raw, user_item};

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

/// Review F01 at the default bound: a user item under three page budgets of standalone usage
/// readings. The run is undecided past the budget, so the newest page is refused after reading
/// at most the budget plus one source read, and the copy never holds more than that.
#[test]
fn a_usage_run_three_budgets_long_is_refused_within_one_budget_of_reads() {
    let budget = ReadLimits::CANDIDATE.page_bytes;
    let usage_bytes = usage_item(2).byte_len() as u64;
    let usages = 3 * budget / usage_bytes;
    let mut items = vec![user_item("u1", 1, "the oldest question")];
    items.extend((2..usages + 2).map(usage_item));
    let service = service(items);

    let reply = read(&service, PageSelector::Newest, 200);

    assert!(
        matches!(reply, ReadPageReply::MessageTooLarge { .. }),
        "{reply:?}"
    );
    let counters = service.counters();
    let reads_per_budget = budget / (usage_bytes * u64::from(SOURCE_ITEMS_PER_READ));
    assert!(
        counters.source_reads_total <= reads_per_budget + 2,
        "{} source reads for a {budget}-byte budget",
        counters.source_reads_total
    );
    assert!(
        counters.copy_bytes_peak <= 2 * budget,
        "the copy held {} bytes",
        counters.copy_bytes_peak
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
