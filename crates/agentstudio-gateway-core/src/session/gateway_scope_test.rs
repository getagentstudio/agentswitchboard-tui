use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};

use super::{GatewayScope, SessionEndpointResolver, SessionRoutes};
use crate::remote::person_link_session_list::tests::summary;
use agentstudio_gateway_contract::session_list_wire::{ListedSession, SessionListReply};
use central_link_protocol::person_link_rpc::PersonSessionState;
use fleet_identity_protocol::HarnessKind;

fn endpoint(endpoint_id: &str) -> EndpointRef {
    EndpointRef {
        service_id: "01900000-0000-7000-8000-000000000060".to_owned(),
        endpoint_id: endpoint_id.to_owned(),
    }
}

fn session(endpoint_id: &str, session_id: &str) -> SessionRef {
    SessionRef {
        endpoint: endpoint(endpoint_id),
        session_id: session_id.to_owned(),
    }
}

#[test]
fn a_single_session_scope_allows_only_that_session() {
    // Arrange
    let scope = GatewayScope::Single(session("mac-one", "s-a"));

    // Act
    let allowed = [
        scope.allows(&session("mac-one", "s-a")),
        scope.allows(&session("mac-one", "s-b")),
        scope.allows(&session("mac-two", "s-a")),
    ];

    // Assert
    assert_eq!(allowed, [true, false, false]);
    assert!(scope.allows_endpoint(&endpoint("mac-one")));
}

#[test]
fn an_endpoint_scope_allows_every_session_of_that_endpoint_and_no_other() {
    // Arrange
    let scope = GatewayScope::Endpoint(endpoint("mac-one"));

    // Act
    let allowed = [
        scope.allows(&session("mac-one", "s-a")),
        scope.allows(&session("mac-one", "s-b")),
        scope.allows(&session("mac-two", "s-a")),
    ];

    // Assert
    assert_eq!(allowed, [true, true, false]);
    assert!(scope.allows_endpoint(&endpoint("mac-one")));
}

#[test]
fn machine_scope_checks_both_service_and_endpoint() {
    let service = endpoint("claude-local").service_id;
    let scope = GatewayScope::machine(
        service.clone(),
        ["claude-local".into(), "antigravity-local".into()].into(),
    )
    .unwrap();
    assert!(scope.allows(&session("claude-local", "a")));
    assert!(scope.allows(&session("antigravity-local", "b")));
    assert!(!scope.allows(&session("codex-local", "a")));
    let mut other = session("claude-local", "a");
    other.endpoint.service_id = "01900000-0000-7000-8000-000000000061".into();
    assert!(!scope.allows(&other));
    assert!(GatewayScope::machine(String::new(), ["x".into()].into()).is_err());
    assert!(GatewayScope::machine(service.clone(), Default::default()).is_err());
    assert!(GatewayScope::machine(service, ["x".into(), "Bad".into()].into()).is_err());
}

#[test]
fn only_scoped_rows_matching_the_requested_workspace_survive() {
    let missing = scoped_list(Some("a"), &[("one", None), ("two", Some("a"))]);
    assert!(missing.sessions.is_empty());
    assert_eq!(missing.workspace_filter_applied, Some(true));

    let filtered = scoped_list(
        Some("a"),
        &[("one", None), ("one", Some("b")), ("one", Some("a"))],
    );
    assert_eq!(filtered.sessions.len(), 1);
    assert_eq!(filtered.sessions[0].session_id, "one");
    assert_eq!(filtered.sessions[0].workspace_id.as_deref(), Some("a"));
    assert_eq!(filtered.workspace_filter_applied, Some(true));
}

fn scoped_list(workspace: Option<&str>, rows: &[(&str, Option<&str>)]) -> SessionListReply {
    let sessions = rows
        .iter()
        .map(|(name, id)| ListedSession {
            session_state: None,
            registered_at_ms: None,
            machine_label: None,
            machine_id: "m".into(),
            session_id: (*name).into(),
            title: String::new(),
            endpoint: Some(endpoint(name)),
            workspace_id: id.map(str::to_owned),
        })
        .collect();
    GatewayScope::Endpoint(endpoint("one")).filter_list(
        SessionListReply {
            sessions,
            partial: false,
            workspace_filter_applied: None,
        },
        workspace,
    )
}

#[test]
fn empty_source_can_honor_a_workspace_filter() {
    let answer = scoped_list(Some("w"), &[]);
    assert!(answer.sessions.is_empty());
    assert_eq!(answer.workspace_filter_applied, Some(true));
}

#[test]
fn an_out_of_scope_source_still_reports_its_workspace_support() {
    let answer = scoped_list(Some("w"), &[("two", Some("w"))]);
    assert!(answer.sessions.is_empty());
    assert_eq!(answer.workspace_filter_applied, Some(true));
}

#[test]
fn a_nonempty_untagged_source_reports_the_filter_unavailable() {
    let rows = [("one", None), ("two", None)];
    let answer = scoped_list(Some("w"), &rows);
    assert_eq!(answer.workspace_filter_applied, Some(false));
    assert_eq!(answer.sessions.len(), 1);
    assert_eq!(answer.sessions[0].session_id, "one");
    assert_eq!(scoped_list(None, &rows).workspace_filter_applied, None);
}

#[test]
fn machine_resolution_covers_every_harness_state_and_machine_match() {
    let cases = [
        (HarnessKind::Antigravity, "antigravity-local"),
        (HarnessKind::Claude, "claude-local"),
        (HarnessKind::Codex, "codex-local"),
        (HarnessKind::Cursor, "cursor-local"),
    ];
    let routes = SessionRoutes {
        scope: GatewayScope::machine(
            endpoint("one").service_id,
            cases.iter().map(|(_, id)| (*id).to_owned()).collect(),
        )
        .unwrap(),
    };
    let mut row = summary(1, "01938a3e-7c2d-7a11-8b22-334455667741", "one");
    let matching = row.read_address.machine_id.clone();
    let other = "01938a3e-7c2d-7a11-8b22-334455667742".parse().unwrap();
    for (program, id) in cases {
        row.agent_program = program.clone();
        for (state, expected) in [
            (PersonSessionState::Active, Some(endpoint(id))),
            (PersonSessionState::Ended, Some(endpoint(id))),
            (PersonSessionState::Detached, None),
        ] {
            row.session_state = state;
            assert_eq!(
                routes.endpoint_for(&row, &matching),
                expected,
                "{program:?} {state:?}"
            );
            assert_eq!(
                routes.endpoint_for(&row, &other),
                None,
                "{program:?} {state:?}"
            );
        }
    }
    assert_eq!(routes.endpoint_for_session_id("one"), None);
}

#[test]
fn machine_refuses_an_unadmitted_harness() {
    let routes = SessionRoutes {
        scope: GatewayScope::machine(endpoint("one").service_id, ["cursor-local".into()].into())
            .unwrap(),
    };
    let row = summary(1, "01938a3e-7c2d-7a11-8b22-334455667741", "one");
    assert_eq!(
        routes.endpoint_for(&row, &row.read_address.machine_id),
        None
    );
}
