//! Inspect and search through the link source against a scripted link: each is one Router
//! call on the link, answered by the Router's own reply as the link carries it.

use agentstudio_gateway_contract::{
    session_contract::{EndpointRef, SessionReadiness},
    session_read_wire::DecimalPosition,
};
use agentstudio_link_wire::{ConnectionNumber, PageRefusalReason, RouterReadTool};

use super::tests::{ScriptedLink, cancels, link_session};
use super::*;
use crate::remote::link_inspect_search::tests::{
    carried_reply, inspect_reply, live, router_hit, search_reply,
};
use crate::remote::link_page_calls::tests::target;

fn search_request(endpoint: EndpointRef) -> SourceSearchRequest {
    SourceSearchRequest {
        endpoint,
        words: "message 7".to_owned().try_into().unwrap(),
        limit: 10,
    }
}

#[tokio::test]
async fn an_inspect_is_one_router_call_on_the_targets_session() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let inspecting =
        tokio::spawn(async move { source.inspect(InspectArguments { target: target() }).await });

    // Act
    let asked = link.page_asked().await;
    link.hand_on(GatewayOutput::PagePublished {
        request: asked.request_id,
        connection: ConnectionNumber(1),
        page: carried_reply(&inspect_reply("native/thread", live(42))),
    });
    let inspected = inspecting.await.unwrap().unwrap();

    // Assert
    assert_eq!(asked.session, link_session());
    assert!(matches!(
        asked.query,
        PageQuery::RouterCall {
            tool: RouterReadTool::Inspect,
            ..
        }
    ));
    assert!(matches!(
        inspected.readiness,
        SessionReadiness::Live { saved_head, .. } if saved_head == DecimalPosition(42)
    ));
    assert!(link.sent_since().is_empty(), "nothing more was asked");
}

#[tokio::test]
async fn an_inspect_the_daemon_did_not_admit_is_denied() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let inspecting =
        tokio::spawn(async move { source.inspect(InspectArguments { target: target() }).await });

    // Act
    let asked = link.page_asked().await;
    link.hand_on(GatewayOutput::PageEnded {
        request: asked.request_id,
        end: PageEnd::Refused {
            reason: PageRefusalReason::NotAdmitted,
        },
    });

    // Assert
    assert!(matches!(
        inspecting.await.unwrap(),
        Err(SessionSourceError::Denied)
    ));
}

#[tokio::test]
async fn a_search_is_one_router_call_and_returns_the_readable_sessions_hits() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let searching = tokio::spawn(async move {
        source
            .search(search_request(target().endpoint), CancellationToken::new())
            .await
    });

    // Act
    let asked = link.page_asked().await;
    link.hand_on(GatewayOutput::PagePublished {
        request: asked.request_id,
        connection: ConnectionNumber(1),
        page: carried_reply(&search_reply(
            vec![
                router_hit("native/thread", 7, Some("message 7")),
                router_hit("native/hidden", 7, Some("message 7")),
            ],
            switchboard_session_calls::SearchNext::Exhausted,
        )),
    });
    let found = searching.await.unwrap().unwrap();

    // Assert: carried on the one readable session; only its hit comes back, on its target.
    assert_eq!(asked.session, link_session());
    assert!(matches!(
        asked.query,
        PageQuery::RouterCall {
            tool: RouterReadTool::Search,
            ..
        }
    ));
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].target, target());
    assert_eq!(found.hits[0].depth_at_cut, None);
}

#[tokio::test]
async fn a_cancelled_search_cancels_its_call_on_the_link() {
    // Arrange
    let mut link = ScriptedLink::new();
    let source = link.source.clone();
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let searching = tokio::spawn(async move {
        source
            .search(search_request(target().endpoint), token)
            .await
    });
    let asked = link.page_asked().await;

    // Act
    cancellation.cancel();

    // Assert
    assert!(matches!(
        searching.await.unwrap(),
        Err(SourceReadError::Cancelled)
    ));
    assert!(cancels(&link.sent_since(), asked.request_id));
}

#[tokio::test]
async fn a_search_of_an_endpoint_with_no_readable_session_asks_nothing() {
    let mut link = ScriptedLink::new();
    let elsewhere = EndpointRef {
        service_id: "00000000-0000-4000-8000-000000000009".to_owned(),
        endpoint_id: "00000000-0000-4000-8000-000000000009".to_owned(),
    };

    let found = link
        .source
        .search(search_request(elsewhere), CancellationToken::new())
        .await
        .unwrap();

    assert!(found.hits.is_empty() && !found.truncated);
    assert!(link.sent_since().is_empty());
}
