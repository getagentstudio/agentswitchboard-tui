//! The `session_focus` route over the gateway's real Unix socket (R10, M11): which targets a
//! gateway takes a switch for under each scope, and the switch numbers it refuses before any
//! source is asked. Taking only newer switches is the link source's rule, proven against it.

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};

fn private_socket() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    (directory, socket)
}

/// One request on its own connection; the server closes after answering.
async fn exchange(socket: &Path, body: &str) -> String {
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    peer.read_to_string(&mut raw).await.unwrap();
    raw
}

/// A `session_focus` call naming `session_id` on `endpoint_id` with raw `switch_number` text.
fn focus_call(endpoint_id: &str, session_id: &str, switch_number: &str) -> String {
    let fixture = fixture_target();
    format!(
        r#"{{"jsonrpc":"2.0","id":"focus","method":"tools/call","params":{{"name":"session_focus","arguments":{{"target":{{"endpoint":{{"serviceId":"{}","endpointId":"{endpoint_id}"}},"sessionId":"{session_id}"}},"switchNumber":{switch_number}}}}}}}"#,
        fixture.endpoint.service_id
    )
}

/// The status line and body of every call, against one gateway with `scope`.
async fn answers(scope: GatewayScope, calls: &[String]) -> Vec<String> {
    let (_directory, socket) = private_socket();
    let stop = CancellationToken::new();
    let source = Arc::new(FixtureSessionSource::default());
    let server = GatewayServer::bind_scoped(&socket, source, scope, ReadLimits::CANDIDATE)
        .await
        .unwrap()
        .with_fixture_peer();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let mut answered = Vec::new();
    for call in calls {
        answered.push(exchange(&socket, call).await);
    }
    stop.cancel();
    serving.await.unwrap().unwrap();
    answered
}

fn status(response: &str) -> &str {
    response.lines().next().unwrap_or_default()
}

#[tokio::test]
async fn an_endpoint_gateway_takes_a_switch_to_any_session_of_its_endpoint_and_no_other() {
    // Arrange
    let fixture = fixture_target();
    let own = fixture.endpoint.endpoint_id.as_str();
    let calls = [
        focus_call(own, &fixture.session_id, "1"),
        focus_call(own, "another-session", "2"),
        focus_call("other-endpoint", &fixture.session_id, "3"),
    ];

    // Act
    let answered = answers(GatewayScope::Endpoint(fixture.endpoint.clone()), &calls).await;

    // Assert
    assert_eq!(status(&answered[0]), "HTTP/1.1 200 OK", "{}", answered[0]);
    assert!(
        answered[0].contains(r#""accepted":true"#),
        "{}",
        answered[0]
    );
    assert!(answered[0].contains(r#""currentSwitchNumber":1"#));
    assert_eq!(status(&answered[1]), "HTTP/1.1 200 OK", "{}", answered[1]);
    assert!(answered[1].contains(r#""currentSwitchNumber":2"#));
    assert_eq!(
        status(&answered[2]),
        "HTTP/1.1 403 Forbidden",
        "{}",
        answered[2]
    );
}

#[tokio::test]
async fn a_single_session_gateway_refuses_a_switch_to_any_other_session() {
    // Arrange
    let fixture = fixture_target();
    let own = fixture.endpoint.endpoint_id.as_str();
    let calls = [
        focus_call(own, &fixture.session_id, "1"),
        focus_call(own, "another-session", "2"),
    ];

    // Act
    let answered = answers(GatewayScope::Single(fixture.clone()), &calls).await;

    // Assert
    assert_eq!(status(&answered[0]), "HTTP/1.1 200 OK", "{}", answered[0]);
    assert_eq!(
        status(&answered[1]),
        "HTTP/1.1 403 Forbidden",
        "{}",
        answered[1]
    );
}

#[tokio::test]
async fn switch_zero_and_a_malformed_switch_are_invalid_frames() {
    // Arrange
    let fixture = fixture_target();
    let own = fixture.endpoint.endpoint_id.as_str();
    let calls = [
        focus_call(own, &fixture.session_id, "0"),
        focus_call(own, &fixture.session_id, "-1"),
        focus_call(own, &fixture.session_id, r#""1""#),
    ];

    // Act
    let answered = answers(GatewayScope::Endpoint(fixture.endpoint.clone()), &calls).await;

    // Assert
    for response in &answered {
        assert_eq!(status(response), "HTTP/1.1 400 Bad Request", "{response}");
    }
}

#[tokio::test]
async fn machine_focus_admits_both_members_and_refuses_an_unlisted_endpoint() {
    let scope = GatewayScope::machine(
        fixture_target().endpoint.service_id,
        ["claude-local".into(), "antigravity-local".into()].into(),
    )
    .unwrap();
    let calls = [
        focus_call("claude-local", "s-one", "1"),
        focus_call("antigravity-local", "s-two", "2"),
        focus_call("other", "s-two", "3"),
    ];
    let replies = answers(scope, &calls).await;
    assert_eq!(
        replies
            .iter()
            .map(|response| status(response))
            .collect::<Vec<_>>(),
        [
            "HTTP/1.1 200 OK",
            "HTTP/1.1 200 OK",
            "HTTP/1.1 403 Forbidden"
        ]
    );
}
