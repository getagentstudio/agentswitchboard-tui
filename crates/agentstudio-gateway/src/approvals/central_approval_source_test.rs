//! The approval source over a real loopback Person-Link: the screen's session is joined to
//! Central's session id, each waiting request is read in full with `approvals/R20` applied, an
//! answer replays under its operation id, and an unreachable Central is never an empty list.

use std::sync::Arc;

use agentstudio_gateway_contract::local_approval_wire::GatewayApprovalAnswer;
use agentstudio_gateway_contract::session_contract::EndpointRef;
use serde_json::json;

use super::*;
use crate::remote::central_person_link::tests::{MACHINE, bounded};
use crate::remote::person_link_approvals::tests::{
    CENTRAL_SESSION, KEPT_SETTING, ONCE_ONLY, OPERATION_A, OPERATION_B, person_client,
    stand_in_central, two_waiting,
};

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
        vec![json!({ "filter": "waiting", "sessionId": CENTRAL_SESSION })]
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
