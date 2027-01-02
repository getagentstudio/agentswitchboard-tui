#![expect(clippy::disallowed_methods, reason = "T-0368")]
use agentstudio_gateway::{
    fixture::fixture_session_source::{FixtureSessionSource, fixture_target},
    unix_http::unix_gateway_server::GatewayServer,
};
use std::{os::unix::fs::PermissionsExt, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn default_server_rejects_same_uid_before_http() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.path().join("gateway.sock");
    let server = GatewayServer::bind(
        &path,
        Arc::new(FixtureSessionSource::default()),
        fixture_target(),
    )
    .await
    .unwrap();
    let mut client = UnixStream::connect(&path).await.unwrap();
    // Queue a complete request before accept. Reaching Hyper would produce a version refusal.
    client
        .write_all(b"GET / HTTP/1.1\r\nHost: gateway\r\n\r\n")
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let mut bytes = Vec::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.read_to_end(&mut bytes),
    )
    .await
    .unwrap();
    stop.cancel();
    serving.await.unwrap().unwrap();
    assert!(
        result.is_ok() || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset)
    );
    assert!(bytes.is_empty(), "{bytes:?}");
}
