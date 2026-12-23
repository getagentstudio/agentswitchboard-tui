//! The list client against a stand-in Central on a real loopback socket.

use std::convert::Infallible;

use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Response, StatusCode};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::*;
use agentstudio_gateway_contract::session_list_wire::ListedSession;

/// What the stand-in Central saw: each request's path and query, and each
/// request whose connection went before it was answered.
struct CentralSeen {
    paths: mpsc::Receiver<String>,
    unanswered: mpsc::Receiver<()>,
}

/// Reports its request as unanswered if dropped before it answered: hyper
/// drops a held request's handler when its connection closes.
struct UnansweredRequest(Option<mpsc::Sender<()>>);

impl UnansweredRequest {
    fn answered(&mut self) {
        self.0 = None;
    }
}

impl Drop for UnansweredRequest {
    fn drop(&mut self) {
        if let Some(unanswered) = self.0.take() {
            let _ = unanswered.try_send(());
        }
    }
}

/// Serves one connection, reporting what it saw, and answering with `reply`
/// once `release` fires (at once when it is `None`).
async fn stand_in_central(
    status: StatusCode,
    reply: &'static str,
    release: Option<oneshot::Receiver<()>>,
) -> (SocketAddr, CentralSeen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (paths_tx, paths) = mpsc::channel(64);
    let (unanswered_tx, unanswered) = mpsc::channel(64);
    let release = std::sync::Arc::new(tokio::sync::Mutex::new(release));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let service = service_fn(move |request: hyper::Request<Incoming>| {
            let paths_tx = paths_tx.clone();
            let release = release.clone();
            let mut unanswered = UnansweredRequest(Some(unanswered_tx.clone()));
            async move {
                let path = request
                    .uri()
                    .path_and_query()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                let _ = paths_tx.try_send(path);
                if let Some(release) = release.lock().await.take() {
                    let _ = release.await;
                }
                unanswered.answered();
                let mut response = Response::new(Full::new(Bytes::from(reply)));
                *response.status_mut() = status;
                Ok::<_, Infallible>(response)
            }
        });
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await;
    });
    (address, CentralSeen { paths, unanswered })
}

const TWO_SESSIONS: &str = r#"{"sessions":[{"machineId":"m-1","sessionId":"s-1","title":"Fix the parser"},{"machineId":"m-1","sessionId":"s-2","title":"Parser tests"}]}"#;

#[tokio::test]
async fn the_list_and_its_title_filter_are_read_from_central() {
    // Arrange
    let (address, mut seen) = stand_in_central(StatusCode::OK, TWO_SESSIONS, None).await;
    let filter = TitleFilter::try_from("parser & tests/é".to_owned()).unwrap();

    // Act
    let reply = CentralSessionListClient::new(address)
        .list(Some(&filter), CancellationToken::new())
        .await
        .unwrap();

    // Assert: Central's rows, and the filter sent to Central encoded.
    assert_eq!(
        reply.sessions,
        vec![
            ListedSession {
                session_state: None,
                registered_at_ms: None,
                machine_label: None,
                endpoint: None,
                workspace_id: None,
                machine_id: "m-1".to_owned(),
                session_id: "s-1".to_owned(),
                title: "Fix the parser".to_owned(),
            },
            ListedSession {
                session_state: None,
                registered_at_ms: None,
                machine_label: None,
                endpoint: None,
                workspace_id: None,
                machine_id: "m-1".to_owned(),
                session_id: "s-2".to_owned(),
                title: "Parser tests".to_owned(),
            },
        ]
    );
    assert_eq!(
        seen.paths.recv().await.unwrap(),
        "/v1/sessions?title=parser%20%26%20tests%2F%C3%A9"
    );
}

#[tokio::test]
async fn a_refusing_or_garbled_central_is_named() {
    let (refusing, _) = stand_in_central(StatusCode::SERVICE_UNAVAILABLE, "", None).await;
    let (garbled, _) = stand_in_central(StatusCode::OK, "{\"rows\":[]}", None).await;

    let refused = CentralSessionListClient::new(refusing)
        .list(None, CancellationToken::new())
        .await;
    let unread = CentralSessionListClient::new(garbled)
        .list(None, CancellationToken::new())
        .await;

    assert_eq!(refused, Err(CentralListError::HttpStatus(503)));
    assert_eq!(unread, Err(CentralListError::MalformedReply));
}

#[tokio::test]
async fn a_cancelled_read_ends_cancelled_and_closes_its_connection_while_central_holds_its_answer()
{
    // Arrange: Central holds its answer until released, which never happens.
    let (_release_tx, release_rx) = oneshot::channel();
    let (address, mut seen) =
        stand_in_central(StatusCode::OK, TWO_SESSIONS, Some(release_rx)).await;
    let cancellation = CancellationToken::new();
    let client = CentralSessionListClient::new(address);
    let reading = tokio::spawn({
        let cancellation = cancellation.clone();
        async move { client.list(None, cancellation).await }
    });

    // Act: cancel once Central has the request.
    assert_eq!(seen.paths.recv().await.unwrap(), "/v1/sessions");
    cancellation.cancel();
    let outcome = reading.await.unwrap();

    // Assert: cancelled, and Central saw the connection go unanswered.
    assert_eq!(outcome, Err(CentralListError::Cancelled));
    assert_eq!(seen.unanswered.recv().await, Some(()));
}
