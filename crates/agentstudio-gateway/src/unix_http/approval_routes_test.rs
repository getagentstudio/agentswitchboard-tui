//! The approval tools over the gateway's real Unix socket, answered by the fixture's seeded
//! stand-in for Central: a list, an answer, a second client answering first, a replay, a
//! gateway with no approval source, and a target outside the gateway's scope.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::approvals::fixture_approval_source::FixtureApprovalSource;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use crate::unix_http::unix_gateway_server::GatewayServer;
use tokio_util::sync::CancellationToken;

const RUN_TESTS: &str = "01938a3e-7c2d-7a11-8b22-3344556678a1";
const OPERATION_TUI: &str = "01938a3e-7c2d-7d11-8b22-3344556679a1";
const OPERATION_SECOND: &str = "01938a3e-7c2d-7d11-8b22-3344556679a2";

fn private_socket() -> (tempfile::TempDir, PathBuf) {
    // The process's own temporary directory (`TMPDIR`), as the driving route tests use.
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // Leave room for the per-session temporary directory under macOS SUN_LEN.
    let socket = directory.path().join("gw");
    (directory, socket)
}

/// One tool call on its own connection; answers the status line and the JSON body.
async fn call(socket: &Path, tool: &str, arguments: &Value) -> (String, Value) {
    let body = json!({
        "jsonrpc": "2.0", "id": "call", "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    peer.read_to_string(&mut raw).await.unwrap();
    let status = raw.lines().next().unwrap_or_default().to_owned();
    let json = raw
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

fn target() -> Value {
    serde_json::to_value(fixture_target()).unwrap()
}

fn decide(operation_id: &str, option_id: u8) -> Value {
    json!({
        "target": target(), "requestId": RUN_TESTS, "operationId": operation_id,
        "answer": { "kind": "approval", "optionId": option_id },
    })
}

async fn serve(
    approvals: Option<FixtureApprovalSource>,
) -> (tempfile::TempDir, PathBuf, CancellationToken) {
    let (directory, socket) = private_socket();
    let stop = CancellationToken::new();
    let server = GatewayServer::bind(
        &socket,
        Arc::new(FixtureSessionSource::default()),
        fixture_target(),
    )
    .await
    .unwrap()
    .with_fixture_peer();
    let server = match approvals {
        Some(approvals) => server.with_approval_source(approvals),
        None => server,
    };
    tokio::spawn(server.serve(stop.clone()));
    (directory, socket, stop)
}

#[tokio::test]
async fn an_answer_is_saved_once_and_a_second_client_first_is_already_decided() {
    // Arrange
    let (_directory, socket, stop) = serve(Some(
        FixtureApprovalSource::seeded(fixture_target()).unwrap(),
    ))
    .await;
    let list = json!({ "target": target() });

    // Act
    let (listed_status, listed) = call(&socket, "session_approvals_list", &list).await;
    let (_, second_first) = call(&socket, "approval_decide", &decide(OPERATION_SECOND, 3)).await;
    let (_, tui_late) = call(&socket, "approval_decide", &decide(OPERATION_TUI, 1)).await;
    let (_, tui_replay) = call(&socket, "approval_decide", &decide(OPERATION_TUI, 1)).await;
    let (_, after) = call(&socket, "session_approvals_list", &list).await;

    // Assert
    assert_eq!(listed_status, "HTTP/1.1 200 OK");
    let items = &listed["result"]["structuredContent"]["items"];
    assert_eq!(listed["result"]["structuredContent"]["status"], "ready");
    assert_eq!(items.as_array().unwrap().len(), 3);
    let always = |index: usize| -> Vec<Value> {
        items[index]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["allowAlways"].clone())
            .collect()
    };
    assert_eq!(always(0), vec![json!(false), json!(false), json!(false)]);
    assert_eq!(always(1), vec![json!(false), json!(true), json!(false)]);
    assert_eq!(
        second_first["result"]["structuredContent"],
        json!({ "kind": "savedDecision" })
    );
    assert_eq!(
        tui_late["result"]["structuredContent"]["kind"],
        "alreadyDecided"
    );
    assert_eq!(
        tui_replay["result"]["structuredContent"]["kind"],
        "alreadyDecided"
    );
    assert_eq!(
        after["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    stop.cancel();
}

#[tokio::test]
async fn without_a_source_the_list_is_unavailable_not_empty() {
    // Arrange
    let (_directory, socket, stop) = serve(None).await;

    // Act
    let (_, listed) = call(
        &socket,
        "session_approvals_list",
        &json!({ "target": target() }),
    )
    .await;
    let (_, decided) = call(&socket, "approval_decide", &decide(OPERATION_TUI, 1)).await;

    // Assert
    assert_eq!(
        listed["result"]["structuredContent"]["status"],
        "unavailable"
    );
    assert_eq!(
        decided["result"]["structuredContent"]["kind"],
        "unavailable"
    );
    stop.cancel();
}

#[tokio::test]
async fn a_target_outside_the_gateway_is_refused() {
    // Arrange
    let (_directory, socket, stop) = serve(Some(
        FixtureApprovalSource::seeded(fixture_target()).unwrap(),
    ))
    .await;
    let mut outside = target();
    outside["sessionId"] = json!("someone-else");

    // Act
    let (status, refused) = call(
        &socket,
        "session_approvals_list",
        &json!({ "target": outside }),
    )
    .await;

    // Assert
    assert_eq!(status, "HTTP/1.1 403 Forbidden");
    assert_eq!(refused["envelopeError"]["code"], "scopeDenied");
    stop.cancel();
}

#[tokio::test]
async fn dismiss_question_reaches_the_fixture_as_declined() {
    use crate::approvals::session_approval_source::{ApprovalDecision, SessionApprovalSource};
    use agentstudio_gateway_contract::local_approval_wire::{
        ApprovalDecideReply, GatewayApprovalAnswer, GatewayQuestionAnswer, GatewayWaitingApproval,
    };

    let source = FixtureApprovalSource::seeded(fixture_target()).unwrap();
    let (_directory, socket, stop) = serve(Some(source.clone())).await;
    let request_id = source
        .list_waiting_approvals(&fixture_target())
        .await
        .unwrap()
        .into_iter()
        .find_map(|item| match item {
            GatewayWaitingApproval::ProviderQuestion { request_id, .. } => Some(request_id),
            _ => None,
        })
        .unwrap();
    let arguments = json!({
        "target":target(),"requestId":request_id,"operationId":OPERATION_TUI,
        "answer":{"kind":"question","answer":{"kind":"declined"}}
    });

    let (_, response) = call(&socket, "approval_decide", &arguments).await;
    assert!(
        source
            .list_waiting_approvals(&fixture_target())
            .await
            .unwrap()
            .iter()
            .all(|item| item.request_id() != request_id)
    );
    // Replaying at the source conflicts if the gateway saved a different answer.
    let replay = source
        .decide_approval(
            &fixture_target(),
            ApprovalDecision {
                request_id,
                operation_id: OPERATION_TUI.into(),
                answer: GatewayApprovalAnswer::Question {
                    answer: GatewayQuestionAnswer::Declined {},
                },
            },
        )
        .await
        .unwrap();

    assert_eq!(
        response["result"]["structuredContent"]["kind"],
        "savedDecision"
    );
    assert_eq!(replay, ApprovalDecideReply::SavedDecision {});
    stop.cancel();
}
