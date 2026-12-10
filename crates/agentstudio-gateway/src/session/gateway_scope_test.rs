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
    assert_eq!(scope.endpoint(), &endpoint("mac-one"));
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
    assert_eq!(scope.endpoint(), &endpoint("mac-one"));
}
