#![cfg(feature = "staged-authority")]
//! The approval source over a real loopback Person-Link: the screen's session is joined to
//! Central's session id, each waiting request is read in full with `approvals/R20` applied, an
//! answer replays under its operation id, and an unreachable Central is never an empty list.

use std::sync::Arc;

use agentstudio_gateway_contract::local_approval_wire::GatewayApprovalAnswer;
use agentstudio_gateway_contract::session_contract::EndpointRef;
use serde_json::json;

use super::*;
use crate::approvals::session_approval_source::{
    ApprovalDecision, ApprovalSourceError, SessionApprovalSource,
};
use crate::remote::central_person_link::tests::{MACHINE, bounded};
use crate::remote::person_link_approvals::tests::{
    CENTRAL_SESSION, KEPT_SETTING, ONCE_ONLY, OPERATION_A, OPERATION_B, OTHER_CENTRAL_SESSION,
    approval_view, person_client, stand_in_central, two_waiting,
};
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, GatewayWaitingApproval},
    session_contract::SessionRef,
};

/// A request raised by another session this person may also see, on the same far Mac.
const OTHER_SESSIONS_REQUEST: &str = "01938a3e-7c2d-7a11-8b22-3344556678b9";

fn source_for(
    central: &crate::remote::central_person_link::tests::FakePersonCentral,
) -> CentralPersonLinkApprovalSource {
    CentralPersonLinkApprovalSource::new(
        Arc::new(person_client(central)),
        MACHINE.parse().unwrap(),
        Default::default(),
    )
}

#[tokio::test]
async fn a_decision_for_a_request_another_session_raised_never_reaches_central() {
    // Arrange: Central also holds a waiting request of another session.
    let state = two_waiting();
    let mut foreign = approval_view(OTHER_SESSIONS_REQUEST, json!({ "kind": "notVerified" }));
    foreign["sessionId"] = json!(OTHER_CENTRAL_SESSION);
    state.lock().unwrap().waiting.push(foreign);
    let central = stand_in_central(state.clone()).await;
    let source = source_for(&central);
    let session = screen_session("s-forty");

    // Act: the screen of `s-forty` answers the other session's request, and an unknown one.
    let foreign_reply = bounded(
        "foreign",
        source.decide_approval(&session, allow(OTHER_SESSIONS_REQUEST, OPERATION_A, 1)),
    )
    .await
    .unwrap();
    let unknown_reply = bounded(
        "unknown",
        source.decide_approval(
            &session,
            allow("01938a3e-7c2d-7a11-8b22-3344556678ff", OPERATION_B, 1),
        ),
    )
    .await
    .unwrap();

    // Assert: both refused here; Central was never asked to decide and the request still waits.
    assert_eq!(
        foreign_reply,
        ApprovalDecideReply::Invalid {
            reason: "this approval belongs to another session".to_owned()
        }
    );
    assert_eq!(
        unknown_reply,
        ApprovalDecideReply::Invalid {
            reason: "this approval is not visible for this session".to_owned()
        }
    );
    let state = state.lock().unwrap();
    assert_eq!(state.decide_calls, 0);
    assert_eq!(state.waiting.len(), 3);
}

#[tokio::test]
async fn a_replay_for_the_right_session_still_reaches_central_after_the_request_ended() {
    // Arrange: this session's request is answered once.
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let source = source_for(&central);
    let session = screen_session("s-forty");
    let first = bounded(
        "first",
        source.decide_approval(&session, allow(ONCE_ONLY, OPERATION_A, 1)),
    )
    .await
    .unwrap();

    // Act: the same operation again, after the request ended.
    let replay = bounded(
        "replay",
        source.decide_approval(&session, allow(ONCE_ONLY, OPERATION_A, 1)),
    )
    .await
    .unwrap();

    // Assert: Central was asked twice and decided once; the replay is its saved result.
    assert_eq!(first, ApprovalDecideReply::SavedDecision {});
    assert_eq!(replay, ApprovalDecideReply::SavedDecision {});
    let state = state.lock().unwrap();
    assert_eq!((state.decide_calls, state.applied_decisions), (2, 1));
}

#[tokio::test]
async fn a_session_on_a_later_page_of_centrals_list_is_found_and_its_approvals_listed() {
    // Arrange: two pages of other Macs' sessions come before `s-forty`'s.
    let state = two_waiting();
    state.lock().unwrap().session_pages_before = 2;
    let mut foreign = approval_view(OTHER_SESSIONS_REQUEST, json!({"kind":"notVerified"}));
    foreign["sessionId"] = json!(OTHER_CENTRAL_SESSION);
    state.lock().unwrap().waiting.push(foreign);
    let central = stand_in_central(state.clone()).await;
    let source = source_for(&central);

    // Act
    let listed = bounded(
        "list",
        source.list_waiting_approvals(&screen_session("s-forty")),
    )
    .await
    .unwrap();

    // Assert
    assert_eq!(listed.len(), 2);
    assert!(!central.calls().iter().any(|call| matches!(
        call,
        central_link_protocol::CentralCall::ReadPersonApproval(_)
    )));
    assert_eq!(
        state.lock().unwrap().list_bodies,
        vec![json!({ "filter": "waiting", "sessionId": CENTRAL_SESSION, "limit": 50 })]
    );
}

#[tokio::test]
async fn a_session_past_the_page_bound_is_unavailable_never_absent() {
    // Arrange: more pages of other sessions than the source reads.
    let state = two_waiting();
    state.lock().unwrap().session_pages_before = 51;
    let central = stand_in_central(state.clone()).await;
    let source = source_for(&central);

    // Act
    let listed = bounded(
        "bounded list",
        source.list_waiting_approvals(&screen_session("s-forty")),
    )
    .await;

    // Assert: the reason names the bound, not the session's absence; no approvals were read.
    let Err(ApprovalSourceError::Unavailable { reason }) = listed else {
        panic!("not unavailable: {listed:?}");
    };
    assert!(reason.contains("first 50 pages"), "{reason}");
    assert!(state.lock().unwrap().list_bodies.is_empty());
}

fn screen_session(session_id: &str) -> SessionRef {
    SessionRef {
        endpoint: EndpointRef {
            service_id: "01938a3e-7c2d-7a11-8b22-334455667790".to_owned(),
            endpoint_id: "far-mac".to_owned(),
        },
        session_id: session_id.to_owned(),
    }
}

fn allow(request_id: &str, operation_id: &str, option_id: u8) -> ApprovalDecision {
    ApprovalDecision {
        request_id: request_id.to_owned(),
        operation_id: operation_id.to_owned(),
        answer: GatewayApprovalAnswer::Approval { option_id },
    }
}

#[tokio::test]
async fn the_waiting_list_is_centrals_for_this_session_with_always_only_where_kept() {
    // Arrange
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let source = CentralPersonLinkApprovalSource::new(
        Arc::new(person_client(&central)),
        MACHINE.parse().unwrap(),
        Default::default(),
    );

    // Act
    let listed = bounded(
        "list",
        source.list_waiting_approvals(&screen_session("s-forty")),
    )
    .await
    .unwrap();

    // Assert: Central was asked for this session's waiting requests by its Central id, and
    // "Always" is offered only on the option kept in the agent's settings.
    assert_eq!(
        state.lock().unwrap().list_bodies,
        vec![json!({ "filter": "waiting", "sessionId": CENTRAL_SESSION, "limit": 50 })]
    );
    let always: Vec<(String, Vec<bool>)> = listed
        .iter()
        .map(|item| match item {
            GatewayWaitingApproval::ProviderApproval {
                request_id,
                options,
                ..
            } => (
                request_id.clone(),
                options.iter().map(|option| option.allow_always).collect(),
            ),
            GatewayWaitingApproval::ProviderQuestion { .. } => panic!("no question was raised"),
            GatewayWaitingApproval::ProviderToolRequest { .. } => {
                panic!("no tool request was raised")
            }
            GatewayWaitingApproval::NotShown { .. } => {
                panic!("both legacy approvals must be shown")
            }
        })
        .collect();
    assert_eq!(
        always,
        vec![
            (ONCE_ONLY.to_owned(), vec![false, false, false]),
            (KEPT_SETTING.to_owned(), vec![false, true, false]),
        ]
    );
}

#[tokio::test]
async fn the_same_answer_twice_is_one_decision_and_a_second_client_first_is_already_decided() {
    // Arrange
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let source = CentralPersonLinkApprovalSource::new(
        Arc::new(person_client(&central)),
        MACHINE.parse().unwrap(),
        Default::default(),
    );
    let session = screen_session("s-forty");

    // Act
    let first = bounded(
        "first",
        source.decide_approval(&session, allow(ONCE_ONLY, OPERATION_A, 1)),
    )
    .await
    .unwrap();
    let again = bounded(
        "again",
        source.decide_approval(&session, allow(ONCE_ONLY, OPERATION_A, 1)),
    )
    .await
    .unwrap();
    state.lock().unwrap().settle_elsewhere(KEPT_SETTING);
    let late = bounded(
        "late",
        source.decide_approval(&session, allow(KEPT_SETTING, OPERATION_B, 1)),
    )
    .await
    .unwrap();
    let left = bounded("left", source.list_waiting_approvals(&session))
        .await
        .unwrap();

    // Assert
    assert_eq!(first, ApprovalDecideReply::SavedDecision {});
    assert_eq!(again, ApprovalDecideReply::SavedDecision {});
    assert!(
        matches!(late, ApprovalDecideReply::AlreadyDecided { ref reason } if reason.starts_with("Answered elsewhere")),
        "{late:?}"
    );
    assert_eq!(state.lock().unwrap().applied_decisions, 2);
    assert!(left.is_empty());
}

#[tokio::test]
async fn a_session_central_does_not_list_is_unavailable_and_a_bad_operation_never_leaves() {
    // Arrange
    let state = two_waiting();
    let central = stand_in_central(state.clone()).await;
    let source = CentralPersonLinkApprovalSource::new(
        Arc::new(person_client(&central)),
        MACHINE.parse().unwrap(),
        Default::default(),
    );

    // Act
    let unknown = bounded(
        "unknown",
        source.list_waiting_approvals(&screen_session("s-other")),
    )
    .await;
    let bad_operation = bounded(
        "bad operation",
        source.decide_approval(
            &screen_session("s-forty"),
            allow(ONCE_ONLY, "not-a-uuid", 1),
        ),
    )
    .await
    .unwrap();

    // Assert: neither is an empty list; a malformed operation id never reaches Central.
    assert!(matches!(
        unknown,
        Err(ApprovalSourceError::Unavailable { .. })
    ));
    assert!(matches!(bad_operation, ApprovalDecideReply::Invalid { .. }));
    assert_eq!(state.lock().unwrap().applied_decisions, 0);
}

#[tokio::test]
async fn approval_open_uses_shared_central_session_id() {
    use crate::remote::link_session_addresses::ReplaceableLinkSessions;
    use crate::remote::person_link_session_list::PersonLinkSessionList;
    use crate::session::gateway_scope::{GatewayScope, SessionRoutes};
    use agentstudio_link_quiche::ManualLinkClock;
    use central_link_protocol::CentralCall;
    for created in [true, false] {
        let central = stand_in_central(two_waiting()).await;
        let addresses = ReplaceableLinkSessions::default();
        let target = screen_session("s-forty");
        let client = Arc::new(person_client(&central));
        let machine: workspace_ids::MachineId = MACHINE.parse().unwrap();
        let source = CentralPersonLinkApprovalSource::new(
            client.clone(),
            machine.clone(),
            addresses.clone(),
        );
        if created {
            addresses.upsert_created(
                target.clone(),
                machine,
                Some(CENTRAL_SESSION.parse().unwrap()),
            );
        } else {
            let routes = SessionRoutes {
                scope: GatewayScope::Endpoint(target.endpoint.clone()),
                session_endpoints: Default::default(),
            };
            let list = PersonLinkSessionList::new(
                client,
                addresses.clone(),
                routes,
                machine,
                Arc::new(ManualLinkClock::at_unix_ms(1)),
            );
            bounded("prime directory", list.initial_refresh())
                .await
                .unwrap();
        }
        assert_eq!(
            addresses.central_session_id(&target).unwrap().to_string(),
            CENTRAL_SESSION
        );
        let prior = central.calls().len();
        let rows = bounded("read approvals", source.list_waiting_approvals(&target))
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(matches!(
            &central.calls()[prior..],
            [CentralCall::ListPersonApprovals(_)]
        ));
    }
}
