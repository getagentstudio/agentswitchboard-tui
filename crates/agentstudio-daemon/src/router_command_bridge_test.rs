//! The bridge's command calls against a stub Router on a real loopback
//! socket, through the source hooks the daemon link calls: what reaches the
//! Router, what comes back to the link, what is refused before any call, the
//! offset each stage piece goes at, and a call in flight when its connection
//! closes. Waits are on the stub's and the bridge's own events, never on time.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::OnceLock;

use agentstudio_link_quiche::ScriptedSource;
use agentstudio_link_wire::wire_limits::MAX_ROUTER_FRAME_BYTES;
use agentstudio_link_wire::{
    CommandArguments, RequestId, RouterReply, SessionRef, StagePieceBytes,
};
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::router_http_client::RouterHttpClient;
use crate::router_read_bridge::BridgeCounters;
use crate::session_workspace_directory::FixedSessionWorkspaces;

use super::*;

const LINK: LinkSerial = LinkSerial(3);
const TICKET: &[u8] = b"swt1.ticket-token";

/// How the stub Router answers every call.
#[derive(Clone)]
enum StubAnswer {
    /// A tool result with this structured content.
    Content(String),
    /// An HTTP error status.
    Status(u16),
    /// Headers, then a body that never ends: the call stays in flight.
    Hold,
}

/// What the stub saw of one request.
#[derive(Debug)]
struct SeenRequest {
    path: String,
    authorization: Option<String>,
    reader: Option<String>,
    body: serde_json::Value,
}

struct StubRouter {
    address: SocketAddr,
    seen: mpsc::UnboundedReceiver<SeenRequest>,
    closed: mpsc::UnboundedReceiver<()>,
}

type StubBody = BoxBody<Bytes, Infallible>;

fn header(request: &Request<Incoming>, name: &str) -> Option<String> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn stub_response(answer: &StubAnswer) -> Response<StubBody> {
    match answer {
        StubAnswer::Content(content) => Response::new(
            Full::new(Bytes::from(format!(
                r#"{{"jsonrpc":"2.0","id":1,"result":{{"content":[],"structuredContent":{content}}}}}"#
            )))
            .boxed(),
        ),
        StubAnswer::Status(code) => {
            let mut response = Response::new(Full::new(Bytes::new()).boxed());
            *response.status_mut() = StatusCode::from_u16(*code).unwrap();
            response
        }
        StubAnswer::Hold => Response::new(
            StreamBody::new(futures_util::stream::pending::<
                Result<Frame<Bytes>, Infallible>,
            >())
            .boxed(),
        ),
    }
}

/// Serves every connection with `answer`, reporting each request and each
/// connection that ended.
async fn stub_router(answer: StubAnswer) -> StubRouter {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (seen_tx, seen) = mpsc::unbounded_channel();
    let (closed_tx, closed) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let seen_tx = seen_tx.clone();
            let closed_tx = closed_tx.clone();
            let answer = answer.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let seen_tx = seen_tx.clone();
                    let answer = answer.clone();
                    async move {
                        let path = request.uri().path().to_owned();
                        let authorization = header(&request, "authorization");
                        let reader = header(&request, "mcp-session-id");
                        let bytes = request.into_body().collect().await.unwrap().to_bytes();
                        if serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["method"]
                            == "tools/list"
                        {
                            return Ok::<_,Infallible>(Response::new(Full::new(Bytes::from_static(br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"session_capabilities"}]}}"#)).boxed()));
                        }
                        let _ = seen_tx.send(SeenRequest {
                            path,
                            authorization,
                            reader,
                            body: serde_json::from_slice(&bytes).unwrap(),
                        });
                        Ok::<_, Infallible>(stub_response(&answer))
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
                let _ = closed_tx.send(());
            });
        }
    });
    StubRouter {
        address,
        seen,
        closed,
    }
}

/// The bridge under test, its answers to the link captured in order.
struct Harness {
    bridge: RouterReadBridge,
    answers: mpsc::UnboundedReceiver<DaemonCommand>,
    counters: Arc<BridgeCounters>,
}

fn harness(router: SocketAddr) -> Harness {
    let mut bridge = RouterReadBridge::new(
        Handle::current(),
        RouterHttpClient::new(router),
        "machine-a".to_owned(),
        Arc::new(FixedSessionWorkspaces::default()),
        Arc::new(OnceLock::new()),
    );
    let (answers_tx, answers) = mpsc::unbounded_channel();
    bridge.commands.answers = Arc::new(move |command| {
        let _ = answers_tx.send(command);
    });
    let counters = bridge.counters();
    Harness {
        bridge,
        answers,
        counters,
    }
}

impl Harness {
    async fn next_answer(&mut self) -> (CommandKey, CommandWireOutcome) {
        match self.answers.recv().await {
            Some(DaemonCommand::AnswerCommand { command, outcome }) => (command, outcome),
            other => panic!("a command answer, not {other:?}"),
        }
    }

    fn started(&self) -> u64 {
        BridgeCounters::read(&self.counters.command_calls_started)
    }
}

fn session() -> SessionRef {
    SessionRef {
        session_id: "session-1".to_owned(),
        history: 4,
    }
}

fn key(request: u64) -> CommandKey {
    CommandKey {
        link: LINK,
        request: RequestId(request),
    }
}

fn ticket() -> WorkspaceTicketBytes {
    WorkspaceTicketBytes::new(TICKET.to_vec()).unwrap()
}

fn call(kind: CommandCallKind, arguments: &str) -> CommandCall {
    CommandCall {
        request_id: RequestId(1),
        session: session(),
        kind,
        arguments: CommandArguments::new(arguments.as_bytes().to_vec()).unwrap(),
    }
}

fn piece(stage_seq: u32, payload: &[u8]) -> CommandPiece {
    CommandPiece {
        request_id: RequestId(u64::from(stage_seq) + 10),
        session: session(),
        stage_id: "stage-1".to_owned(),
        stage_seq,
        payload: StagePieceBytes::new(payload.to_vec()).unwrap(),
    }
}

fn answered(bytes: &str) -> CommandWireOutcome {
    CommandWireOutcome::Answered(RouterReply::new(bytes.as_bytes().to_vec()).unwrap())
}

#[tokio::test]
async fn an_admitted_submit_reaches_the_router_once_and_its_reply_comes_back_as_its_bytes() {
    // Arrange: a receipt with spacing and key order a re-encoding would change.
    let receipt = r#"{"kind":"receipt", "z":1,"a":"é"}"#;
    let mut router = stub_router(StubAnswer::Content(receipt.to_owned())).await;
    let mut harness = harness(router.address);
    let submit = call(
        CommandCallKind::Submit,
        r#"{"requestId":"r-1","action":{"kind":"prompt","text":"hi"},"futureField":true}"#,
    );

    // Act
    let now = harness
        .bridge
        .call_command_on(key(1), &submit, Some(&ticket()));
    let (answered_key, outcome) = harness.next_answer().await;

    // Assert
    let seen = router.seen.recv().await.unwrap();
    assert_eq!(now, CommandAnswer::Later);
    assert_eq!(answered_key, key(1));
    assert_eq!(outcome, answered(receipt));
    assert_eq!(seen.path, "/mcp/session");
    assert_eq!(
        seen.authorization.as_deref(),
        Some("SwitchboardTicket swt1.ticket-token")
    );
    assert_eq!(seen.reader.as_deref(), Some("agentstudio-daemon-link-3"));
    assert_eq!(seen.body["method"], "tools/call");
    assert_eq!(seen.body["params"]["name"], "session_command_submit");
    assert_eq!(
        seen.body["params"]["arguments"],
        serde_json::json!({
            "requestId": "r-1",
            "action": { "kind": "prompt", "text": "hi" },
            "futureField": true,
            "address": {
                "machineId": "machine-a",
                "sessionId": "session-1",
                "attachmentGeneration": 4,
            },
            "readVersion": 2,
        })
    );
    assert!(router.seen.try_recv().is_err(), "sent once");
    assert!(harness.answers.try_recv().is_err(), "answered once");
    assert_eq!(harness.started(), 1);
}

#[tokio::test]
async fn the_routers_recorded_refusal_comes_back_answered_for_the_gateway_to_read() {
    let refusal = r#"{"kind":"refused","reason":"sessionBusy"}"#;
    let router = stub_router(StubAnswer::Content(refusal.to_owned())).await;
    let mut harness = harness(router.address);
    let interrupt = call(
        CommandCallKind::Interrupt,
        r#"{"requestId":"r-2","action":{"kind":"interruptTurn","turnId":"t"}}"#,
    );

    harness
        .bridge
        .call_command_on(key(2), &interrupt, Some(&ticket()));
    let (_, outcome) = harness.next_answer().await;

    assert_eq!(outcome, answered(refusal));
}

#[tokio::test]
async fn a_call_whose_fate_is_unknown_is_unavailable() {
    // Arrange: a closed port, an error status and a reply past the frame limit.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_address = closed.local_addr().unwrap();
    drop(closed);
    let failing = stub_router(StubAnswer::Status(500)).await;
    let too_large = format!("\"{}\"", "a".repeat(MAX_ROUTER_FRAME_BYTES - 1));
    let oversized = stub_router(StubAnswer::Content(too_large)).await;
    let status = call(CommandCallKind::Status, r#"{"requestId":"r-3"}"#);

    for router in [closed_address, failing.address, oversized.address] {
        let mut harness = harness(router);

        // Act
        harness
            .bridge
            .call_command_on(key(3), &status, Some(&ticket()));
        let (_, outcome) = harness.next_answer().await;

        // Assert
        assert_eq!(outcome, CommandWireOutcome::Unavailable, "{router}");
    }
}

#[tokio::test]
async fn bad_arguments_or_no_usable_ticket_are_refused_before_any_router_call() {
    // Arrange
    let mut router = stub_router(StubAnswer::Content("{}".to_owned())).await;
    let mut harness = harness(router.address);
    let not_an_object = call(CommandCallKind::Submit, "[1,2]");
    let owned_field = call(CommandCallKind::Submit, r#"{"readVersion":2}"#);
    let good = call(CommandCallKind::Submit, r#"{"requestId":"r-4"}"#);
    let unusable = WorkspaceTicketBytes::new(b"has space".to_vec()).unwrap();

    // Act
    let answers = [
        harness
            .bridge
            .call_command_on(key(4), &not_an_object, Some(&ticket())),
        harness
            .bridge
            .call_command_on(key(5), &owned_field, Some(&ticket())),
        harness.bridge.call_command_on(key(6), &good, None),
        harness
            .bridge
            .call_command_on(key(7), &good, Some(&unusable)),
    ];

    // Assert
    let bad = refused(CommandRefusalReason::BadRequest);
    let not_admitted = refused(CommandRefusalReason::NotAdmitted);
    assert_eq!(
        answers,
        [bad.clone(), bad, not_admitted.clone(), not_admitted]
    );
    assert_eq!(harness.started(), 0);
    assert!(router.seen.try_recv().is_err());
}

#[tokio::test]
async fn a_stages_pieces_go_at_their_running_byte_offsets() {
    // Arrange: pieces of 3, 5 (one two-byte character) and 2 bytes.
    let taken = r#"{"kind":"pieceTaken"}"#;
    let mut router = stub_router(StubAnswer::Content(taken.to_owned())).await;
    let mut harness = harness(router.address);
    let payloads: [&str; 3] = ["abc", "défg", "hi"];

    // Act: each piece after the last was answered, as the link sends them.
    let mut seen = Vec::new();
    for (stage_seq, payload) in (0_u32..).zip(payloads) {
        let now = harness.bridge.append_stage_piece_on(
            key(10 + u64::from(stage_seq)),
            &piece(stage_seq, payload.as_bytes()),
            Some(&ticket()),
        );
        assert_eq!(now, CommandAnswer::Later);
        let (_, outcome) = harness.next_answer().await;
        assert_eq!(outcome, answered(taken));
        seen.push(router.seen.recv().await.unwrap());
    }

    // Assert
    let appended: Vec<(String, u64, String, String)> = seen
        .iter()
        .map(|seen| {
            let arguments = &seen.body["params"]["arguments"];
            (
                seen.body["params"]["name"].as_str().unwrap().to_owned(),
                arguments["offset"].as_u64().unwrap(),
                arguments["stageId"].as_str().unwrap().to_owned(),
                arguments["piece"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let append = "session_command_stage_append".to_owned();
    assert_eq!(
        appended,
        vec![
            (append.clone(), 0, "stage-1".to_owned(), "abc".to_owned()),
            (append.clone(), 3, "stage-1".to_owned(), "défg".to_owned()),
            (append, 8, "stage-1".to_owned(), "hi".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_piece_out_of_order_or_not_text_is_refused_never_sent_and_moves_nothing() {
    // Arrange: one piece already taken.
    let mut router = stub_router(StubAnswer::Content("{}".to_owned())).await;
    let mut harness = harness(router.address);
    harness
        .bridge
        .append_stage_piece_on(key(10), &piece(0, b"abc"), Some(&ticket()));
    harness.next_answer().await;
    router.seen.recv().await.unwrap();

    // Act: a repeat, a gap, a new stage not from 0, and a cut character.
    let mut from_one = piece(1, b"x");
    from_one.stage_id = "stage-2".to_owned();
    let answers = [
        harness
            .bridge
            .append_stage_piece_on(key(11), &piece(0, b"abc"), Some(&ticket())),
        harness
            .bridge
            .append_stage_piece_on(key(12), &piece(2, b"x"), Some(&ticket())),
        harness
            .bridge
            .append_stage_piece_on(key(13), &from_one, Some(&ticket())),
        harness
            .bridge
            .append_stage_piece_on(key(14), &piece(1, &[0xc3]), Some(&ticket())),
    ];

    // Assert
    let bad = refused(CommandRefusalReason::BadRequest);
    assert_eq!(answers, [bad.clone(), bad.clone(), bad.clone(), bad]);
    assert_eq!(harness.started(), 1);
    assert!(router.seen.try_recv().is_err());
    assert_eq!(
        harness
            .bridge
            .commands
            .cursors
            .get(&(LINK, "stage-1".to_owned())),
        Some(&StageCursor {
            next_seq: 1,
            next_offset: 3
        })
    );
}

#[tokio::test]
async fn a_finalize_or_cancel_lets_go_of_the_stage_it_names() {
    // Arrange: two open stages.
    let router = stub_router(StubAnswer::Content("{}".to_owned())).await;
    let mut harness = harness(router.address);
    for (request, stage) in [(10, "stage-1"), (11, "stage-2")] {
        let mut first = piece(0, b"abc");
        first.stage_id = stage.to_owned();
        harness
            .bridge
            .append_stage_piece_on(key(request), &first, Some(&ticket()));
        harness.next_answer().await;
    }
    let finalize = call(
        CommandCallKind::StageFinalize,
        r#"{"stageId":"stage-1","requestId":"r"}"#,
    );
    let cancel = call(CommandCallKind::StageCancel, r#"{"stageId":"stage-2"}"#);

    // Act
    harness
        .bridge
        .call_command_on(key(20), &finalize, Some(&ticket()));
    let after_finalize: Vec<String> = harness
        .bridge
        .commands
        .cursors
        .keys()
        .map(|(_, stage)| stage.clone())
        .collect();
    harness
        .bridge
        .call_command_on(key(21), &cancel, Some(&ticket()));

    // Assert
    assert_eq!(after_finalize, vec!["stage-2".to_owned()]);
    assert!(harness.bridge.commands.cursors.is_empty());
    assert_eq!(harness.next_answer().await.1, answered("{}"));
    assert_eq!(harness.next_answer().await.1, answered("{}"));
}

#[tokio::test]
async fn a_new_stage_past_the_cursor_bound_has_no_room() {
    // Arrange: every cursor taken.
    let mut router = stub_router(StubAnswer::Content("{}".to_owned())).await;
    let mut harness = harness(router.address);
    for stage in 0..MAX_STAGE_CURSORS {
        harness.bridge.commands.cursors.insert(
            (LinkSerial(9), format!("held-{stage}")),
            StageCursor {
                next_seq: 1,
                next_offset: 1,
            },
        );
    }

    // Act
    let now = harness
        .bridge
        .append_stage_piece_on(key(10), &piece(0, b"abc"), Some(&ticket()));

    // Assert
    assert_eq!(now, refused(CommandRefusalReason::NoRoom));
    assert_eq!(harness.started(), 0);
    assert!(router.seen.try_recv().is_err());
}

#[tokio::test]
async fn a_call_in_flight_when_its_connection_closes_is_aborted_never_answered_or_resent() {
    // Arrange: a call the Router holds open, and stages on this and another
    // connection.
    let mut router = stub_router(StubAnswer::Hold).await;
    let mut harness = harness(router.address);
    let submit = call(CommandCallKind::Submit, r#"{"requestId":"r-5"}"#);
    harness
        .bridge
        .call_command_on(key(30), &submit, Some(&ticket()));
    router.seen.recv().await.unwrap();
    let cursor = StageCursor {
        next_seq: 1,
        next_offset: 3,
    };
    for link in [LINK, LinkSerial(4)] {
        harness
            .bridge
            .commands
            .cursors
            .insert((link, "stage-1".to_owned()), cursor);
    }

    // Act
    harness.bridge.connection_closed_on(LINK);
    router.closed.recv().await.unwrap();

    // Assert: the Router's connection was dropped with the call, which never
    // answered and was never sent again.
    assert_eq!(
        BridgeCounters::read(&harness.counters.command_calls_aborted),
        1
    );
    assert!(harness.answers.try_recv().is_err());
    assert!(router.seen.try_recv().is_err());
    assert_eq!(harness.started(), 1);
    assert!(harness.bridge.commands.tasks.is_empty());
    let kept: Vec<LinkSerial> = harness
        .bridge
        .commands
        .cursors
        .keys()
        .map(|(link, _)| *link)
        .collect();
    assert_eq!(kept, vec![LinkSerial(4)]);
}

#[path = "router_structured_stage_test.rs"]
mod structured_stage;

#[tokio::test]
async fn legacy_connection_keeps_read_one_and_refuses_upload_before_http() {
    let mut router = stub_router(StubAnswer::Content("{}".into())).await;
    let mut harness = harness(router.address);
    harness
        .bridge
        .link_version(LINK, agentstudio_link_wire::WireVersion(1));
    let upload = call(
        CommandCallKind::StageBegin,
        r#"{"verb":{"kind":"attachment"}}"#,
    );
    assert_eq!(
        harness
            .bridge
            .call_command_on(key(1), &upload, Some(&ticket())),
        refused(CommandRefusalReason::BadRequest)
    );
    assert_eq!(harness.started(), 0);
    let status = call(CommandCallKind::Status, r#"{"requestId":"r-1"}"#);
    assert_eq!(
        harness
            .bridge
            .call_command_on(key(2), &status, Some(&ticket())),
        CommandAnswer::Later
    );
    let _ = harness.next_answer().await;
    let seen = router.seen.recv().await.unwrap();
    assert_eq!(seen.body["params"]["name"], "session_command_status");
    assert_eq!(seen.body["params"]["arguments"]["readVersion"], 1);
    assert_eq!(harness.started(), 1);
}
