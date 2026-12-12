//! The client against a stub Router on a real loopback socket: what each call
//! sends, the reply bytes it keeps, and the connection closing when a follow
//! is dropped.

use std::convert::Infallible;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::*;

/// What the stub saw of one request.
#[derive(Debug)]
struct SeenRequest {
    method: hyper::Method,
    path: String,
    authorization: Option<String>,
    reader: Option<String>,
    accept: Option<String>,
    body: serde_json::Value,
}

type StubBody = BoxBody<Bytes, Infallible>;

fn header(request: &Request<Incoming>, name: &str) -> Option<String> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Serves one connection with `answer`, reporting the request and, once the
/// connection ends, that it closed.
async fn stub_router(
    answer: StubBody,
    content_type: &'static str,
) -> (
    SocketAddr,
    oneshot::Receiver<SeenRequest>,
    oneshot::Receiver<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (seen_tx, seen_rx) = oneshot::channel();
    let (closed_tx, closed_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let seen_tx = std::sync::Mutex::new(Some(seen_tx));
        let answer = std::sync::Mutex::new(Some(answer));
        let service = service_fn(move |request: Request<Incoming>| {
            let seen_tx = seen_tx.lock().unwrap().take();
            let answer = answer.lock().unwrap().take();
            async move {
                let method = request.method().clone();
                let path = request.uri().path().to_owned();
                let authorization = header(&request, "authorization");
                let reader = header(&request, "mcp-session-id");
                let accept = header(&request, "accept");
                let bytes = request.into_body().collect().await.unwrap().to_bytes();
                if let Some(seen_tx) = seen_tx {
                    let _ = seen_tx.send(SeenRequest {
                        method,
                        path,
                        authorization,
                        reader,
                        accept,
                        body: if bytes.is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::from_slice(&bytes).unwrap()
                        },
                    });
                }
                let mut response = Response::new(answer.unwrap());
                response.headers_mut().insert(
                    hyper::header::CONTENT_TYPE,
                    hyper::header::HeaderValue::from_static(content_type),
                );
                Ok::<_, Infallible>(response)
            }
        });
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await;
        let _ = closed_tx.send(());
    });
    (address, seen_rx, closed_rx)
}

fn credential() -> RouterCredential {
    RouterCredential::from_ticket_bytes(b"swt1.ticket-token").unwrap()
}

fn reader() -> ReaderSessionId {
    ReaderSessionId::new("link-7".to_owned()).unwrap()
}

#[tokio::test]
async fn a_unary_call_sends_the_ticket_and_reader_and_keeps_the_routers_bytes() {
    // Arrange: a reply whose structured content has unusual spacing and key
    // order, which a re-encoding would change.
    let reply =
        r#"{"jsonrpc":"2.0","id":1,"result":{"content":[],"structuredContent":{"z":1, "a":"é"}}}"#;
    let (address, seen, _closed) =
        stub_router(Full::new(Bytes::from(reply)).boxed(), "application/json").await;
    let client = RouterHttpClient::new(address);

    // Act
    let answer = client
        .call(
            RouterReadTool::Page,
            &serde_json::json!({ "limit": 20 }),
            &credential(),
            &reader(),
        )
        .await
        .unwrap();

    // Assert
    let seen = seen.await.unwrap();
    assert_eq!(answer.as_str(), r#"{"z":1, "a":"é"}"#);
    assert_eq!(
        seen.authorization.as_deref(),
        Some("SwitchboardTicket swt1.ticket-token")
    );
    assert_eq!(seen.reader.as_deref(), Some("link-7"));
    assert_eq!(
        seen.accept.as_deref(),
        Some("application/json, text/event-stream")
    );
    assert_eq!(seen.body["method"], "tools/call");
    assert_eq!(seen.body["params"]["name"], "session_read_page");
    assert_eq!(
        seen.body["params"]["arguments"],
        serde_json::json!({ "limit": 20 })
    );
}

#[tokio::test]
async fn a_follow_yields_frames_then_its_end_and_dropping_it_closes_the_connection() {
    // Arrange: the stub holds its stream open after two events.
    let (events_tx, events_rx) = mpsc::unbounded_channel::<Bytes>();
    let body = StreamBody::new(futures_util::stream::unfold(
        events_rx,
        |mut rx| async move {
            rx.recv()
                .await
                .map(|bytes| (Ok::<_, Infallible>(Frame::data(bytes)), rx))
        },
    ))
    .boxed();
    let (address, _seen, closed) = stub_router(body, "text/event-stream").await;
    let client = RouterHttpClient::new(address);
    let FollowReply::Stream(mut follow) = client
        .follow(&serde_json::json!({}), &credential(), &reader())
        .await
        .unwrap()
    else {
        panic!("a follow over an event stream");
    };

    // Act
    events_tx
        .send(Bytes::from(format!(
            "data: {{\"jsonrpc\":\"2.0\",\"method\":\"{FOLLOW_FRAME_NOTIFICATION}\",\"params\":{{\"frame\":{{\"kind\":\"event\",\"ordinal\":\"1\"}}}}}}\n\n"
        )))
        .unwrap();
    let first = follow.next_event().await.unwrap();
    drop(follow);

    // Assert: the frame's bytes are the Router's, and the stub's connection
    // ends once the follow is dropped, with its stream still open.
    let Some(FollowStreamEvent::Frame(frame)) = first else {
        panic!("a frame first");
    };
    assert_eq!(frame.get(), r#"{"kind":"event","ordinal":"1"}"#);
    closed.await.unwrap();
}

#[test]
fn a_follow_result_is_its_end_and_anything_else_is_refused() {
    let end = parse_follow_event(
        r#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"kind":"end"}}}"#,
    )
    .unwrap();
    let stray = parse_follow_event(r#"{"jsonrpc":"2.0","method":"other","params":{"frame":{}}}"#);

    let FollowStreamEvent::End(reply) = end else {
        panic!("the result is the end");
    };
    assert_eq!(reply.as_str(), r#"{"kind":"end"}"#);
    assert!(matches!(stray, Err(RouterCallError::MalformedReply(_))));
}

#[tokio::test]
async fn an_unreachable_router_is_named_as_unreachable() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);

    let refused = RouterHttpClient::new(address)
        .call(
            RouterReadTool::Inspect,
            &serde_json::json!({}),
            &credential(),
            &reader(),
        )
        .await;

    assert!(matches!(refused, Err(RouterCallError::Unreachable(_))));
}

#[test]
fn a_credential_is_visible_ascii_within_the_routers_cap() {
    assert!(RouterCredential::from_ticket_bytes(b"").is_none());
    assert!(RouterCredential::from_ticket_bytes(b"has space").is_none());
    assert!(RouterCredential::from_ticket_bytes(&vec![b'a'; MAX_CREDENTIAL_BYTES]).is_some());
    assert!(RouterCredential::from_ticket_bytes(&vec![b'a'; MAX_CREDENTIAL_BYTES + 1]).is_none());
}

#[tokio::test]
async fn closing_a_reader_deletes_only_that_session_with_its_ticket() {
    let (address, seen, _closed) =
        stub_router(Full::new(Bytes::new()).boxed(), "application/json").await;

    RouterHttpClient::new(address)
        .close_reader(&credential(), &reader())
        .await
        .unwrap();

    let request = seen.await.unwrap();
    assert_eq!(request.method, hyper::Method::DELETE);
    assert_eq!(request.path, "/mcp/session");
    assert_eq!(request.reader.as_deref(), Some("link-7"));
    assert_eq!(
        request.authorization.as_deref(),
        Some("SwitchboardTicket swt1.ticket-token")
    );
    assert_eq!(
        request.accept.as_deref(),
        Some("application/json, text/event-stream")
    );
    assert!(request.body.is_null());
}
