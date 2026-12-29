use std::collections::BTreeMap;

use agentstudio_gateway_contract::{
    session_contract::{EndpointRef, SessionRef},
    session_read_wire::SearchHitRef,
};
use agentstudio_link_wire::{PageFailureReason, RouterReply};

use super::*;

const PAGE_FIXTURES: &str = include_str!(
    "../../../agentstudio-gateway-contract/contract/router-read-contract/PageResponse.fixtures.json"
);
const HISTORY: &str = "01890f2e-7b4c-7cc0-98c4-000000000004";
const PIN: &str = "01890f2e-7b4c-7cc0-98c4-000000000005";

#[derive(serde::Deserialize)]
struct Examples {
    examples: Vec<Example>,
}

#[derive(serde::Deserialize)]
struct Example {
    name: String,
    value: Box<RawValue>,
}

/// The Router's reply to one page fixture, by name, exactly as the Router wrote it.
pub(crate) fn fixture(name: &str) -> String {
    let examples: Examples = serde_json::from_str(PAGE_FIXTURES).unwrap();
    let example = examples
        .examples
        .into_iter()
        .find(|example| example.name == name)
        .unwrap();
    example.value.get().to_owned()
}

/// What the link carries for a Router reply: each item as its own frame, in the Router's
/// bytes, and the rest of the reply as the answered ending (as the daemon splits it).
pub(crate) fn carried(reply: &str) -> CheckedPage {
    let mut fields: BTreeMap<String, Box<RawValue>> = serde_json::from_str(reply).unwrap();
    let mut items = Vec::new();
    if let Some(body) = fields.remove("body") {
        let mut body: BTreeMap<String, Box<RawValue>> = serde_json::from_str(body.get()).unwrap();
        let raw: Vec<Box<RawValue>> =
            serde_json::from_str(body.remove("items").unwrap().get()).unwrap();
        items = raw
            .iter()
            .map(|item| RouterFrame::new(item.get().as_bytes().to_vec()).unwrap())
            .collect();
        let body = RawValue::from_string(serde_json::to_string(&body).unwrap()).unwrap();
        fields.insert("body".into(), body);
    }
    let reply = RouterReply::new(serde_json::to_vec(&fields).unwrap()).unwrap();
    CheckedPage {
        end: PageEnd::Answered {
            item_count: u32::try_from(items.len()).unwrap(),
            reply: Box::new(reply),
        },
        items,
    }
}

pub(crate) fn target() -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            endpoint_id: "00000000-0000-4000-8000-000000000002".to_owned(),
        },
        session_id: "native/thread".to_owned(),
    }
}

fn request(selector: SourcePageSelector) -> SourcePageRequest {
    SourcePageRequest {
        target: target(),
        selector,
        item_limit: 20,
        max_bytes: 400 * 1024,
    }
}

/// The call's arguments completed the way the daemon completes them, read back as the
/// Router's own page request.
fn as_router_request(query: &PageQuery) -> router::PageRequest {
    let PageQuery::RouterCall { tool, arguments } = query else {
        panic!("a page read is a Router call, got {query:?}");
    };
    assert_eq!(*tool, RouterReadTool::Page);
    let mut call: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(arguments.as_bytes()).unwrap();
    assert!(!call.contains_key("address") && !call.contains_key("readVersion"));
    call.insert(
        "address".into(),
        serde_json::json!({
            "machineId": "01890f2e-7b4c-7cc0-98c4-000000000001",
            "sessionId": "native/thread",
            "attachmentGeneration": 2,
        }),
    );
    call.insert("readVersion".into(), 1.into());
    serde_json::from_value(serde_json::Value::Object(call)).unwrap()
}

#[test]
fn every_selector_is_the_routers_own_page_request_without_what_the_daemon_owns() {
    // Arrange
    let hit = SearchHitRef {
        history_id: HISTORY.to_owned(),
        item_id: "item-a".to_owned(),
        place: DecimalPosition(7),
        revision: DecimalPosition(41),
    };
    let older = SourcePageSelector::OlderThan {
        pin_id: PIN.to_owned(),
        before: DecimalPosition(7),
    };

    // Act
    let newest = as_router_request(&page_query(&request(SourcePageSelector::Newest)).unwrap());
    let older = as_router_request(&page_query(&request(older)).unwrap());
    let around =
        as_router_request(&page_query(&request(SourcePageSelector::Around { hit })).unwrap());

    // Assert
    assert_eq!(newest.selector, router::PageSelector::Newest);
    assert_eq!(newest.limit.get(), 20);
    assert_eq!(newest.max_bytes.get(), 400 * 1024);
    let router::PageSelector::OlderThan { pin_id, before } = older.selector else {
        panic!("older than stays older than");
    };
    assert_eq!((pin_id.as_str(), before.get()), (PIN, 7));
    let router::PageSelector::Around { target } = around.selector else {
        panic!("around stays around");
    };
    assert_eq!(target.history_id.as_str(), HISTORY);
    assert_eq!(target.item_id.as_str(), "item-a");
    assert_eq!((target.place.get(), target.revision.get()), (7, 41));
}

#[test]
fn a_read_the_router_could_never_answer_asks_nothing_of_the_link() {
    let not_a_pin = SourcePageSelector::OlderThan {
        pin_id: "pin-from-a-fixture".to_owned(),
        before: DecimalPosition(7),
    };
    let mut no_items = request(SourcePageSelector::Newest);
    no_items.item_limit = 0;

    assert_eq!(
        page_query(&request(not_a_pin)),
        Err(PageCallRefusal::NotARouterName)
    );
    assert_eq!(page_query(&no_items), Err(PageCallRefusal::EmptyBudget));
}

#[test]
fn a_routers_page_comes_back_with_its_items_byte_for_byte_and_its_pin_cut_and_edges() {
    // Arrange
    let reply = fixture("newest-page");
    let page = carried(&reply);
    let sent: Vec<Vec<u8>> = page
        .items
        .iter()
        .map(|item| item.as_bytes().to_vec())
        .collect();

    // Act
    let outcome = page_outcome(page).unwrap();

    // Assert
    let SourcePageOutcome::Page(page) = outcome else {
        panic!("a page, got {outcome:?}");
    };
    assert_eq!(page.pin_id, PIN);
    assert_eq!(
        page.as_of,
        SessionPosition::SavedHistory {
            history_id: HISTORY.to_owned(),
            event: DecimalPosition(41),
        }
    );
    let received: Vec<Vec<u8>> = page
        .items
        .iter()
        .map(|item| item.as_str().as_bytes().to_vec())
        .collect();
    assert_eq!(received, sent);
    assert_eq!(
        page.older,
        PageEdge::More {
            from: DecimalPosition(7)
        }
    );
    assert_eq!(page.newer, PageEdge::Exhausted);
    assert_eq!(page.hit, None);
}

#[test]
fn each_router_ending_reaches_the_gateway_as_its_own_outcome() {
    let outcome = |name: &str| page_outcome(carried(&fixture(name)));

    let around = outcome("around-changed-hit").unwrap();
    assert!(matches!(
        around,
        SourcePageOutcome::Page(SourcePage {
            hit: Some(HitMatch::Changed),
            ..
        })
    ));
    assert_eq!(
        outcome("item-too-large").unwrap(),
        SourcePageOutcome::ItemTooLarge {
            needed_bytes: 600_000
        }
    );
    assert_eq!(
        outcome("hit-expired").unwrap(),
        SourcePageOutcome::HitExpired
    );
    assert_eq!(
        outcome("pin-expired").unwrap(),
        SourcePageOutcome::StartAgain(StartAgainReason::PinExpired)
    );
    assert!(matches!(
        outcome("refused"),
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
}

#[test]
fn every_router_start_again_reason_keeps_its_own_name() {
    let reasons = [
        (router::StartAgainReason::PinExpired, "pinExpired"),
        (router::StartAgainReason::HistoryReplaced, "historyReplaced"),
        (router::StartAgainReason::RunRestarted, "runRestarted"),
        (
            router::StartAgainReason::AttachmentChanged,
            "attachmentChanged",
        ),
        (router::StartAgainReason::PositionUnknown, "positionUnknown"),
    ];

    for (reason, name) in reasons {
        let mapped = serde_json::to_value(start_again_reason(reason)).unwrap();
        assert_eq!(mapped, name, "{reason:?}");
        assert_eq!(serde_json::to_value(reason).unwrap(), name);
    }
}

#[test]
fn a_384_kib_item_comes_back_whole_and_unchanged() {
    // Arrange: the newest-page reply with its one item's text grown to 384 KiB in all.
    let reply = fixture("newest-page");
    let page = carried(&reply);
    let item = std::str::from_utf8(page.items[0].as_bytes()).unwrap();
    let padding = 384 * 1024 - item.len();
    let large = item.replace(
        "deploy failed",
        &format!("deploy failed{}", "x".repeat(padding)),
    );
    assert_eq!(large.len(), 384 * 1024);
    let page = CheckedPage {
        items: vec![RouterFrame::new(large.as_bytes().to_vec()).unwrap()],
        end: page.end,
    };

    // Act
    let outcome = page_outcome(page).unwrap();

    // Assert
    let SourcePageOutcome::Page(page) = outcome else {
        panic!("a page, got {outcome:?}");
    };
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].as_str(), large);
}

#[test]
fn a_page_without_the_routers_answer_says_only_what_the_link_knows() {
    let denied = |end| {
        matches!(
            page_ending(end),
            SourceReadError::Source(SessionSourceError::Denied)
        )
    };
    let unavailable = |end| {
        matches!(
            page_ending(end),
            SourceReadError::Source(SessionSourceError::Unavailable)
        )
    };

    assert!(denied(PageEnd::Refused {
        reason: PageRefusalReason::NotAdmitted
    }));
    assert!(denied(PageEnd::Refused {
        reason: PageRefusalReason::UnknownSession
    }));
    assert!(unavailable(PageEnd::Refused {
        reason: PageRefusalReason::TicketRequired
    }));
    assert!(unavailable(PageEnd::Failed {
        reason: PageFailureReason::NoProgress
    }));
    assert!(matches!(
        page_ending(PageEnd::Failed {
            reason: PageFailureReason::RouterUnreachable
        }),
        SourceReadError::Source(SessionSourceError::RouterUnreachable)
    ));
    assert!(matches!(
        page_ending(PageEnd::Cancelled),
        SourceReadError::Cancelled
    ));
}

#[test]
fn a_reply_that_still_holds_its_items_or_lost_some_is_refused() {
    // Arrange: the reply as the Router wrote it, items and all, and one with an item gone.
    let reply = fixture("newest-page");
    let whole = CheckedPage {
        items: Vec::new(),
        end: PageEnd::Answered {
            item_count: 0,
            reply: Box::new(RouterReply::new(reply.as_bytes().to_vec()).unwrap()),
        },
    };
    let mut short = carried(&reply);
    short.items.clear();

    // Act / Assert: neither is a page the gateway shows.
    assert!(page_outcome(whole).is_err());
    assert!(page_outcome(short).is_err());
}

#[test]
fn driven_message_survives_page_reassembly_with_or_without_a_body_reference() {
    for referenced in [false, true] {
        // Arrange
        let mut reply: serde_json::Value = serde_json::from_str(&fixture("newest-page")).unwrap();
        let item = &mut reply["body"]["items"][0];
        item["body"]["body"]["displayAlias"] = "msg_sender".into();
        if referenced {
            item["body"]["body"]["bodyRef"] = serde_json::json!({
                "blobId": "01890f2e-7b4c-7cc0-98c4-000000000006",
                "fullBytes": "8192",
                "mediaType": "text/plain",
                "name": "prompt.txt",
                "partOrder": 0,
                "sha256Hex": "a".repeat(64),
            });
        }
        let expected = item.to_string();

        // Act
        let outcome = page_outcome(carried(&reply.to_string())).unwrap();

        // Assert
        let SourcePageOutcome::Page(page) = outcome else {
            panic!("expected the driven message page, got {outcome:?}");
        };
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].as_str(), expected);
    }
}
