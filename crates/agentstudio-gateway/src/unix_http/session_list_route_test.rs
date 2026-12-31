//! The `session_list` route over the gateway's real Unix socket, answered
//! from a stand-in Central (R38; stand-in for sessions/DEL-22, A24).

use std::net::SocketAddr;

use bytes::Bytes;
use http_body_util::Full;
use hyper::Response;
use hyper::server::conn::http1 as server_http1;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::*;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use crate::remote::central_session_list::CentralSessionListClient;

/// A stand-in Central that answers every list read with two sessions and
/// reports each path it was asked for.
async fn stand_in_central() -> (SocketAddr, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (paths_tx, paths_rx) = mpsc::channel(64);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let paths_tx = paths_tx.clone();
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let _ = paths_tx.try_send(
                        request
                            .uri()
                            .path_and_query()
                            .map(ToString::to_string)
                            .unwrap_or_default(),
                    );
                    async move {
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(
                            br#"{"sessions":[{"machineId":"m-1","sessionId":"s-1","title":"Fix the parser"}]}"#,
                        ))))
                    }
                });
                let _ = server_http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (address, paths_rx)
}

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

const LIST_WITH_FILTER: &str = r#"{"jsonrpc":"2.0","id":"list","method":"tools/call","params":{"name":"session_list","arguments":{"titleFilter":"parser"}}}"#;

#[tokio::test]
async fn the_session_list_is_answered_from_central_with_its_filter() {
    // Arrange
    let (central, mut paths) = stand_in_central().await;
    let (settled, readiness) = tokio::sync::oneshot::channel();
    let (_directory, socket) = private_socket();
    let stop = CancellationToken::new();
    let server = GatewayServer::bind_for_endpoint(
        &socket,
        Arc::new(FixtureSessionSource::default()),
        fixture_target().endpoint,
    )
    .await
    .unwrap()
    .with_fixture_peer()
    .with_directory_readiness(readiness)
    .with_central_session_list(CentralSessionListClient::new(central));
    let serving = tokio::spawn(server.serve(stop.clone()));

    // Act
    // Socket service must not wait for the initial directory signal.
    let response = exchange(&socket, LIST_WITH_FILTER).await;
    settled.send(()).unwrap();

    // Assert
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
    assert!(response.contains(
        r#""structuredContent":{"sessions":[{"machineId":"m-1","sessionId":"s-1","title":"Fix the parser"}]}"#
    ));
    assert_eq!(paths.recv().await.unwrap(), "/v1/sessions?title=parser");
    let workspace = |id: &str| {
        LIST_WITH_FILTER.replace(
            "\"titleFilter\"",
            &format!("\"workspaceId\":\"{id}\",\"titleFilter\""),
        )
    };
    let unavailable = exchange(&socket, &workspace("01900000-0000-7000-8000-000000000060")).await;
    assert!(unavailable.contains("\"workspaceFilterApplied\":false"));
    let invalid = exchange(&socket, &workspace("01900000-0000-4000-8000-000000000060")).await;
    assert!(invalid.contains("\"invalidFrame\""));
    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_gateway_without_central_refuses_the_list_as_out_of_scope() {
    let (_directory, socket) = private_socket();
    let stop = CancellationToken::new();
    let server = GatewayServer::bind(
        &socket,
        Arc::new(FixtureSessionSource::default()),
        fixture_target(),
    )
    .await
    .unwrap()
    .with_fixture_peer();
    let serving = tokio::spawn(server.serve(stop.clone()));

    let response = exchange(&socket, LIST_WITH_FILTER).await;

    assert!(response.starts_with("HTTP/1.1 403 Forbidden"), "{response}");
    assert!(response.contains("\"code\":\"scopeDenied\""));
    stop.cancel();
    serving.await.unwrap().unwrap();
}
