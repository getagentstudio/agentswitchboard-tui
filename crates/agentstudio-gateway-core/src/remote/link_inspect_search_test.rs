//! Inspect and search mapped against replies built with the Router's own types at the pinned
//! revision, so every reply here is one the real Router can send.

use agentstudio_gateway_contract::session_contract::EndpointRef;
use agentstudio_link_wire::RouterReply;
use switchboard_session_payloads::BoundedText;
use workspace_ids::SessionReadAddress;

use super::*;

const MACHINE: &str = "01890f2e-7b4c-7cc0-98c4-000000000001";
const HISTORY: &str = "01890f2e-7b4c-7cc0-98c4-000000000004";
const RUN: &str = "01890f2e-7b4c-7cc0-98c4-000000000006";
const RESULT: &str = "01890f2e-7b4c-7cc0-98c4-000000000007";

pub(crate) fn target(session_id: &str) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            endpoint_id: "00000000-0000-4000-8000-000000000002".to_owned(),
        },
        session_id: session_id.to_owned(),
    }
}

fn link_session(session_id: &str) -> LinkSessionRef {
    LinkSessionRef {
        session_id: session_id.to_owned(),
        history: 2,
    }
}

fn address(session_id: &str) -> SessionReadAddress {
    SessionReadAddress {
        machine_id: MACHINE.parse().unwrap(),
        session_id: session_id.parse().unwrap(),
        attachment_generation: 2_u64.try_into().unwrap(),
    }
}

/// What the link carries for a Router reply that holds no items: the whole reply as the
/// answered ending, as the daemon hands it on.
pub(crate) fn carried_reply(reply: &str) -> CheckedPage {
    CheckedPage {
        items: Vec::new(),
        end: PageEnd::Answered {
            item_count: 0,
            reply: Box::new(RouterReply::new(reply.as_bytes().to_vec()).unwrap()),
        },
    }
}

pub(crate) fn inspect_reply(session_id: &str, readiness: router::SessionReadiness) -> String {
    let reply: router::InspectResponse = router::SessionCallResponse::Ok {
        address: address(session_id),
        waiting_prompts: Vec::new(),
        unreadable_waiting: None,
        body: router::InspectBody { readiness },
    };
    serde_json::to_string(&reply).unwrap()
}

pub(crate) fn live(saved_head: u64) -> router::SessionReadiness {
    router::SessionReadiness::Live {
        history_id: HISTORY.parse().unwrap(),
        saved_head: router::IssuedPosition::from(saved_head),
        router_run_id: RUN.parse().unwrap(),
    }
}

pub(crate) fn router_hit(session_id: &str, place: u64, snippet: Option<&str>) -> router::SearchHit {
    router::SearchHit {
        address: address(session_id),
        hit: router::SearchHitRef {
            history_id: HISTORY.parse().unwrap(),
            item_id: format!("item-{place:04}").parse().unwrap(),
            place: switchboard_session_payloads::ItemOrder::from(place),
            revision: router::IssuedPosition::from(place + 100),
        },
        matched_field: router::SearchMatchedField::AssistantText,
        snippet: snippet.map(BoundedText::whole),
    }
}

pub(crate) fn search_reply(hits: Vec<router::SearchHit>, next: router::SearchNext) -> String {
    let reply = router::SearchResponse::Ok {
        body: router::SearchBody {
            result_id: RESULT.parse().unwrap(),
            hits,
            next,
            truncated: false,
        },
    };
    serde_json::to_string(&reply).unwrap()
}

/// The call's arguments completed the way the daemon completes them (`router_call_shapes`).
fn completed(
    query: &PageQuery,
    tool: RouterReadTool,
    owned: serde_json::Value,
) -> serde_json::Value {
    let PageQuery::RouterCall {
        tool: asked,
        arguments,
    } = query
    else {
        panic!("a Router call, got {query:?}");
    };
    assert_eq!(*asked, tool);
    let mut call: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(arguments.as_bytes()).unwrap();
    for field in ["address", "machineId", "readVersion"] {
        assert!(!call.contains_key(field), "{field} is the daemon's");
    }
    call.extend(owned.as_object().unwrap().clone());
    call.insert("readVersion".into(), 1.into());
    serde_json::Value::Object(call)
}

#[test]
fn inspect_and_search_are_the_routers_own_requests_without_what_the_daemon_owns() {
    // Arrange
    let words: SearchWords = "build failed".to_owned().try_into().unwrap();

    // Act
    let inspect = completed(
        &inspect_query().unwrap(),
        RouterReadTool::Inspect,
        serde_json::json!({ "address": address("native/thread") }),
    );
    let search = completed(
        &search_query(&words, 25).unwrap(),
        RouterReadTool::Search,
        serde_json::json!({ "machineId": MACHINE }),
    );

    // Assert
    let inspect: router::InspectRequest = serde_json::from_value(inspect).unwrap();
    assert_eq!(inspect.address, address("native/thread"));
    let search: router::SearchRequest = serde_json::from_value(search).unwrap();
    assert_eq!(search.limit.get(), 25);
    let router::SearchSelector::Words { words } = search.selector else {
        panic!("a new search names its words");
    };
    assert_eq!(words.as_str(), "build failed");
}

#[test]
fn a_search_of_no_hits_asks_nothing_of_the_link() {
    let words: SearchWords = "x".to_owned().try_into().unwrap();

    assert!(matches!(
        search_query(&words, 0),
        Err(SessionSourceError::Unavailable)
    ));
}

#[test]
fn inspect_tells_a_running_session_from_a_saved_one() {
    // Arrange
    let saved = router::SessionReadiness::SavedNotLoaded {
        history_id: HISTORY.parse().unwrap(),
        saved_head: router::IssuedPosition::from(9_007_199_254_740_993),
    };

    // Act
    let running = inspect_outcome(
        target("native/thread"),
        &carried_reply(&inspect_reply("native/thread", live(42))),
    )
    .unwrap();
    let saved = inspect_outcome(
        target("native/thread"),
        &carried_reply(&inspect_reply("native/thread", saved)),
    )
    .unwrap();

    // Assert
    assert_eq!(running.target, target("native/thread"));
    assert_eq!(
        running.readiness,
        SessionReadiness::Live {
            history_id: HISTORY.to_owned(),
            saved_head: DecimalPosition(42),
            router_run_id: RUN.to_owned(),
        }
    );
    assert_eq!(
        saved.readiness,
        SessionReadiness::SavedNotLoaded {
            history_id: HISTORY.to_owned(),
            saved_head: DecimalPosition(9_007_199_254_740_993),
        }
    );
}

#[test]
fn an_inspect_the_router_refused_is_denied_and_any_other_ending_is_unavailable() {
    // Arrange
    let refused: router::InspectResponse = router::SessionCallResponse::Ending {
        ending: router::SessionReadEnding::Refused,
    };
    let recovering: router::InspectResponse = router::SessionCallResponse::Ending {
        ending: router::SessionReadEnding::Authorized {
            ending: router::AuthorizedSessionEnding::Unavailable {
                address: address("native/thread"),
                reason: router::UnavailableReason::Recovering,
            },
        },
    };
    let as_reply = |reply: &router::InspectResponse| serde_json::to_string(reply).unwrap();
    let with_items = CheckedPage {
        items: vec![agentstudio_link_wire::RouterFrame::new(b"{}".to_vec()).unwrap()],
        ..carried_reply(&inspect_reply("native/thread", live(1)))
    };

    // Act
    let refused = inspect_outcome(target("native/thread"), &carried_reply(&as_reply(&refused)));
    let recovering = inspect_outcome(
        target("native/thread"),
        &carried_reply(&as_reply(&recovering)),
    );
    let with_items = inspect_outcome(target("native/thread"), &with_items);

    // Assert
    assert!(matches!(refused, Err(SessionSourceError::Denied)));
    assert!(matches!(recovering, Err(SessionSourceError::Unavailable)));
    assert!(matches!(with_items, Err(SessionSourceError::Unavailable)));
}

#[test]
fn search_keeps_only_hits_in_sessions_this_gateway_may_read_without_depth_or_cut() {
    // Arrange
    let readable = [
        (target("native/thread"), link_session("native/thread")),
        (target("native/other"), link_session("native/other")),
    ];
    let reply = search_reply(
        vec![
            router_hit("native/thread", 7, Some("the build failed")),
            router_hit("native/hidden", 8, Some("not this one")),
            router_hit("native/other", 9, None),
        ],
        router::SearchNext::Exhausted,
    );

    // Act
    let found = search_outcome(&carried_reply(&reply), &readable).unwrap();

    // Assert
    assert!(!found.truncated);
    let kept: Vec<(&str, &str)> = found
        .hits
        .iter()
        .map(|hit| (hit.target.session_id.as_str(), hit.hit.item_id.as_str()))
        .collect();
    assert_eq!(
        kept,
        [
            ("native/thread", "item-0007"),
            ("native/other", "item-0009")
        ]
    );
    let first = &found.hits[0];
    assert_eq!(first.snippet.as_deref(), Some("the build failed"));
    assert_eq!(first.hit.history_id, HISTORY);
    assert_eq!(
        (first.hit.place, first.hit.revision),
        (DecimalPosition(7), DecimalPosition(107))
    );
    assert_eq!(first.matched_field, SearchMatchedField::AssistantText);
    assert_eq!(found.hits[1].snippet, None);
    assert!(
        found
            .hits
            .iter()
            .all(|hit| hit.depth_at_cut.is_none() && hit.cut.is_none())
    );
}

#[test]
fn a_search_with_further_pages_is_truncated_and_a_refused_one_is_denied() {
    // Arrange
    let readable = [(target("native/thread"), link_session("native/thread"))];
    let more = search_reply(
        vec![router_hit("native/thread", 7, None)],
        router::SearchNext::More { from_hit: 1 },
    );
    let refused = serde_json::to_string(&router::SearchResponse::Ending {
        ending: router::MachineReadEnding::Refused,
    })
    .unwrap();

    // Act
    let more = search_outcome(&carried_reply(&more), &readable).unwrap();
    let refused = search_outcome(&carried_reply(&refused), &readable);

    // Assert
    assert!(more.truncated);
    assert!(matches!(
        refused,
        Err(SourceReadError::Source(SessionSourceError::Denied))
    ));
}
