#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! The driving tools over the real Unix socket (M4, gw/DEL-05: R42–R44, R49, R50, A17), through
//! the public `GatewayServer`, over the fixture source and over the link source with a scripted
//! daemon. The scripted daemon reads what the gateway puts on the link and answers as the
//! Router would; the link source's one clock is a manual clock the case moves.

use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration};

use agentstudio_gateway::{
    fixture::fixture_session_source::{FixtureSessionSource, fixture_target},
    remote::{link_session_addresses::FixedLinkSessions, link_session_source::LinkSessionSource},
    session::session_source::SessionSource,
    unix_http::unix_gateway_server::{GatewayError, GatewayServer},
};
use agentstudio_link_quiche::{GatewayCommand, GatewayOutput, ManualLinkClock};
use agentstudio_link_wire::{
    CommandCall, CommandCallKind, CommandPiece, CommandReply, CommandWireOutcome, ConnectionNumber,
    RouterReply, SessionRef as LinkSessionRef,
};
use futures_util::stream;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    time,
};
use tokio_util::sync::CancellationToken;

/// The most any causal wait may take before the test fails; it never decides a pass.
const FAILURE_DEADLINE: Duration = Duration::from_secs(10);
const UNIX_MS: u64 = 1_800_000_000_000;

fn command_id(n: u16) -> String {
    format!("01936b2e-1a2b-7c3d-8e4f-{n:012x}")
}

struct Running {
    socket: PathBuf,
    stop: CancellationToken,
    serving: tokio::task::JoinHandle<Result<(), GatewayError>>,
    _directory: tempfile::TempDir,
}

impl Running {
    async fn shut(self) {
        self.stop.cancel();
        self.serving.await.unwrap().unwrap();
    }
}

async fn serve<Source: SessionSource + 'static>(source: Source) -> Running {
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let server = GatewayServer::bind(&socket, source, fixture_target())
        .await
        .unwrap()
        .with_fixture_peer();
    let serving = tokio::spawn(server.serve(stop.clone()));
    Running {
        socket,
        stop,
        serving,
        _directory: directory,
    }
}

/// One tool call over the socket: the response's status line and structured content.
async fn call(socket: PathBuf, tool: &str, arguments: Value) -> (String, Value) {
    let body = json!({
        "jsonrpc": "2.0", "id": tool, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(&socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    time::timeout(FAILURE_DEADLINE, peer.read_to_string(&mut raw))
        .await
        .unwrap()
        .unwrap();
    let status = raw.lines().next().unwrap_or_default().to_owned();
    let content = raw
        .split("\r\n\r\n")
        .nth(1)
        .and_then(|body| serde_json::from_str::<Value>(body).ok())
        .map_or(Value::Null, |body| {
            body["result"]["structuredContent"].clone()
        });
    (status, content)
}

fn prompt(n: u16, verb: &str, text: &str) -> Value {
    json!({
        "requestId": command_id(n),
        "expiresAtMs": UNIX_MS + 60_000,
        "action": { "kind": verb, "parts": [{ "kind": "text", "text": text }], "settings": {} },
    })
}

fn stop(n: u16) -> Value {
    json!({ "requestId": command_id(n), "action": { "kind": "interruptTurn", "targetTurnId": "turn-1" } })
}

fn submit(request: Value) -> Value {
    json!({ "target": fixture_target(), "request": request })
}

/// The fixture decides each command at once, records a prompt in its history, answers a repeat
/// with its saved answer and a conflicting repeat with nothing taken (R42).
#[tokio::test]
async fn the_fixture_drives_prompt_stop_status_and_body_range_and_answers_a_repeat_once() {
    let running = serve(Arc::new(FixtureSessionSource::default())).await;
    let socket = || running.socket.clone();
    let saved_head = || async {
        let (_, inspected) = call(
            socket(),
            "provider_session_inspect",
            json!({ "target": fixture_target() }),
        )
        .await;
        inspected["readiness"]["savedHead"].clone()
    };

    let head_before = saved_head().await;
    let (status, queued) = call(
        socket(),
        "session_command_submit",
        submit(prompt(1, "queuePrompt", "hi")),
    )
    .await;
    let head_after_prompt = saved_head().await;
    let (_, repeated) = call(
        socket(),
        "session_command_submit",
        submit(prompt(1, "queuePrompt", "hi")),
    )
    .await;
    let (_, conflicting) = call(
        socket(),
        "session_command_submit",
        submit(prompt(1, "queuePrompt", "other")),
    )
    .await;
    let head_after_repeats = saved_head().await;
    let (_, stopped) = call(socket(), "session_command_interrupt", submit(stop(2))).await;
    let (_, not_a_stop) = call(
        socket(),
        "session_command_interrupt",
        submit(prompt(3, "autoPrompt", "x")),
    )
    .await;
    let (_, asked) = call(
        socket(),
        "session_command_status",
        json!({ "target": fixture_target(), "commandId": command_id(1) }),
    )
    .await;
    let (_, never_sent) = call(
        socket(),
        "session_command_status",
        json!({ "target": fixture_target(), "commandId": command_id(4) }),
    )
    .await;
    let (_, range) = call(
        socket(),
        "session_command_body_range",
        json!({ "target": fixture_target(), "commandId": command_id(5), "request": { "blobId": "b", "offset": 0, "maxBytes": 64 } }),
    )
    .await;

    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    // The fixture's history ends at 2^53 - 1 + 1; the prompt is the next event.
    assert_eq!(
        queued["outcome"],
        json!({ "kind": "onRecord", "receipt": 9_007_199_254_740_993_u64 })
    );
    assert_eq!(queued["commandId"], command_id(1));
    // The prompt joined the history once; neither repeat added an entry.
    assert_eq!(head_before, json!("9007199254740992"));
    assert_eq!(head_after_prompt, json!("9007199254740993"));
    assert_eq!(head_after_repeats, head_after_prompt);
    assert_eq!(repeated, queued);
    assert_eq!(
        conflicting["outcome"],
        json!({ "kind": "notTaken", "reason": "conflictingContent" })
    );
    assert_eq!(stopped["outcome"]["kind"], "onRecord");
    assert_eq!(
        not_a_stop["outcome"],
        json!({ "kind": "notTaken", "reason": "badRequest" })
    );
    assert_eq!(asked, queued);
    assert_eq!(never_sent["outcome"], json!({ "kind": "unknownCommand" }));
    assert_eq!(range["outcome"], json!({ "kind": "read" }));
    running.shut().await;
}

/// A driving call for a session outside the gateway's scope, or not in the tool's shape, is
/// refused at the envelope; nothing is decided.
#[tokio::test]
async fn a_driving_call_outside_the_scope_or_not_in_its_shape_is_refused() {
    let running = serve(Arc::new(FixtureSessionSource::default())).await;
    let mut other = fixture_target();
    other.session_id = "ses_other".to_owned();

    let (outside, _) = call(
        running.socket.clone(),
        "session_command_submit",
        json!({ "target": other, "request": prompt(1, "queuePrompt", "hi") }),
    )
    .await;
    let (misshapen, _) = call(
        running.socket.clone(),
        "session_command_status",
        json!({ "target": fixture_target(), "commandId": command_id(1), "extra": 1 }),
    )
    .await;

    assert!(outside.starts_with("HTTP/1.1 403"), "{outside}");
    assert!(misshapen.starts_with("HTTP/1.1 400"), "{misshapen}");
    running.shut().await;
}

/// One upward message the gateway put on the link.
enum Upward {
    Call(ConnectionNumber, CommandCall),
    Piece(ConnectionNumber, CommandPiece),
}

/// The link source with a scripted daemon at the far end of the link.
struct LinkRig {
    running: Running,
    sent: mpsc::UnboundedReceiver<GatewayCommand>,
    outputs: mpsc::UnboundedSender<GatewayOutput>,
    clock: ManualLinkClock,
}

async fn link_rig() -> LinkRig {
    let (to_link, sent) = mpsc::unbounded_channel();
    let (outputs, handed_on) = mpsc::unbounded_channel();
    let handed_on = stream::unfold(handed_on, |mut handed_on| async move {
        handed_on.recv().await.map(|output| (output, handed_on))
    });
    let clock = ManualLinkClock::at_unix_ms(UNIX_MS);
    let addresses = FixedLinkSessions::new([(
        fixture_target(),
        LinkSessionRef {
            session_id: "native/thread".to_owned(),
            history: 2,
        },
    )]);
    let source = LinkSessionSource::new(
        Arc::new(move |command| {
            let _ = to_link.send(command);
        }),
        handed_on,
        Arc::new(addresses),
    )
    .with_command_driving(Arc::new(clock.clone()), Some(ConnectionNumber(1)));
    LinkRig {
        running: serve(source).await,
        sent,
        outputs,
        clock,
    }
}

impl LinkRig {
    /// The next command call the gateway put on the link, with the connection it named.
    async fn next_call(&mut self) -> (ConnectionNumber, CommandCall) {
        match time::timeout(FAILURE_DEADLINE, self.sent.recv())
            .await
            .unwrap()
        {
            Some(GatewayCommand::SendCommandCall { connection, call }) => (connection, call),
            other => panic!("a command call, not {other:?}"),
        }
    }

    /// The next call or piece the gateway put on the link.
    async fn next_upward(&mut self) -> Upward {
        match time::timeout(FAILURE_DEADLINE, self.sent.recv())
            .await
            .unwrap()
        {
            Some(GatewayCommand::SendCommandPiece { connection, piece }) => {
                Upward::Piece(connection, piece)
            }
            Some(GatewayCommand::SendCommandCall { connection, call }) => {
                Upward::Call(connection, call)
            }
            other => panic!("a call or a piece, not {other:?}"),
        }
    }

    /// The next call the gateway let go of on the link: its connection and number.
    async fn next_retired(&mut self) -> (ConnectionNumber, agentstudio_link_wire::RequestId) {
        match time::timeout(FAILURE_DEADLINE, self.sent.recv())
            .await
            .unwrap()
        {
            Some(GatewayCommand::RetireCommandCall {
                connection,
                request,
            }) => (connection, request),
            other => panic!("a retired call, not {other:?}"),
        }
    }

    fn answer(&self, connection: ConnectionNumber, call: &CommandCall, reply: Value) {
        self.answer_request(connection, call.request_id, reply);
    }

    fn answer_request(
        &self,
        connection: ConnectionNumber,
        request: agentstudio_link_wire::RequestId,
        reply: Value,
    ) {
        let reply = RouterReply::new(serde_json::to_vec(&reply).unwrap()).unwrap();
        self.outputs
            .send(GatewayOutput::CommandReply {
                connection,
                reply: CommandReply {
                    request_id: request,
                    outcome: CommandWireOutcome::Answered(reply),
                },
            })
            .unwrap();
    }

    fn arguments(call: &CommandCall) -> Value {
        serde_json::from_slice(call.arguments.as_bytes()).unwrap()
    }
}

#[path = "driving_link_cases.rs"]
mod driving_link_cases;
