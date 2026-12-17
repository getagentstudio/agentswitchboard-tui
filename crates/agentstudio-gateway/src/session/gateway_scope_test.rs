use agentstudio_gateway_contract::session_contract::{EndpointRef, SessionRef};

use super::GatewayScope;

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
fn list_scope_precedes_workspace_filter_and_missing_metadata_is_visible() {
    use agentstudio_gateway_contract::session_list_wire::{ListedSession, SessionListReply};
    let scope = GatewayScope::Endpoint(endpoint("one"));
    let row = |ep: &str, workspace: Option<&str>| ListedSession {
        machine_id: "m".into(),
        session_id: ep.into(),
        title: ep.into(),
        endpoint: Some(endpoint(ep)),
        workspace_id: workspace.map(str::to_owned),
    };
    let reply = |sessions| SessionListReply {
        sessions,
        workspace_filter_applied: None,
    };
    let missing = scope.filter_list(
        reply(vec![row("one", None), row("two", Some("a"))]),
        Some("a"),
    );
    assert_eq!(missing.sessions, [row("one", None)]);
    assert_eq!(missing.workspace_filter_applied, Some(false));
    let filtered = scope.filter_list(
        reply(vec![
            row("one", None),
            row("one", Some("b")),
            row("one", Some("a")),
        ]),
        Some("a"),
    );
    assert_eq!(filtered.sessions, [row("one", Some("a"))]);
    assert_eq!(filtered.workspace_filter_applied, Some(true));
}
