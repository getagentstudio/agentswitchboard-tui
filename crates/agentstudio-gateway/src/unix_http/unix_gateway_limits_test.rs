use super::*;
use crate::fixture::{
    fixture_session_source::{FixtureSessionSource, fixture_target},
    read_clock::ManualClock,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

struct ListeningGateway {
    _directory: tempfile::TempDir,
    socket: PathBuf,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), GatewayError>>,
    clock: ManualClock,
    observations: Arc<Semaphore>,
}

impl ListeningGateway {
    async fn start() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.path().join("limits.sock");
        let clock = ManualClock::default();
        let server = GatewayServer::bind(
            &socket,
            Arc::new(FixtureSessionSource::default()),
            fixture_target(),
        )
        .await
        .unwrap()
        .with_fixture_peer()
        .with_clock(ReadClock::Manual(clock.clone()));
        let observations = server.observations.clone();
        let stop = CancellationToken::new();
        let task = tokio::spawn(server.serve(stop.clone()));
        Self {
            _directory: directory,
            socket,
            stop,
            task,
            clock,
            observations,
        }
    }

    async fn stop(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }

    async fn connect(&self) -> UnixStream {
        UnixStream::connect(&self.socket).await.unwrap()
    }

    async fn observe(&self) -> (UnixStream, String) {
        let body = serde_json::json!({
            "jsonrpc": "2.0", "id": "watch", "method":"tools/call",
            "params":{"name":"events_observe","arguments":{
                "target":fixture_target(),"timeoutSeconds":60,"maxEvents":100,"maxBytes":1048576
            }}
        })
        .to_string();
        let mut socket = self.connect().await;
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        while !response.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            assert!(socket.read_buf(&mut response).await.unwrap() > 0);
        }
        (socket, String::from_utf8(response).unwrap())
    }
}

const STATS: &str = r#"{"jsonrpc":"2.0","id":"stats","method":"tools/call","params":{"name":"gateway_stats","arguments":{}}}"#;

#[tokio::test]
async fn connection_cap_refuses_33rd_concurrent_socket_until_a_slot_closes() {
    let gateway = ListeningGateway::start().await;
    assert_eq!(MAX_CONCURRENT_GATEWAY_CONNECTIONS, 32);
    let mut held = Vec::new();
    for _ in 0..32 {
        held.push(gateway.connect().await);
    }
    // Each incomplete header has actually reached Hyper, beyond the accept queue.
    gateway.clock.until_sleeping(32).await;
    let mut excess = gateway.connect().await;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{STATS}",
        STATS.len()
    );
    if let Err(error) = excess.write_all(request.as_bytes()).await {
        assert!(matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        ));
    }
    let mut reply = [0; 1];
    match excess.read(&mut reply).await {
        Ok(count) => assert_eq!(count, 0),
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset),
    }
    drop(held.pop().unwrap());
    gateway.clock.until_sleeping(31).await;
    let mut replacement = gateway.connect().await;
    replacement.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    replacement.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(response.contains("\"pageRequestsTotal\""));
    gateway.stop().await;
}

#[tokio::test]
async fn observation_cap_returns_unavailable_on_17th_and_releases_permit_on_drop() {
    let gateway = ListeningGateway::start().await;
    assert_eq!(MAX_CONCURRENT_OBSERVATIONS, 16);
    let mut held = Vec::new();
    for _ in 0..16 {
        let (socket, reply) = gateway.observe().await;
        assert!(reply.starts_with("HTTP/1.1 200 OK") && reply.contains("text/event-stream"));
        held.push(socket);
    }
    let (mut excess, mut reply) = gateway.observe().await;
    assert!(!reply.contains("text/event-stream"));
    excess.read_to_string(&mut reply).await.unwrap();
    let (_, body) = reply.split_once("\r\n\r\n").unwrap();
    let refused: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(refused["id"], "watch");
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["kind"],
        "unavailable"
    );

    drop(held.pop().unwrap());
    // Wait for server-side body retirement, then exercise admission through HTTP again.
    drop(gateway.observations.acquire().await.unwrap());
    let (_replacement, reply) = gateway.observe().await;
    assert!(reply.starts_with("HTTP/1.1 200 OK") && reply.contains("text/event-stream"));
    gateway.stop().await;
}

#[tokio::test]
async fn stalled_http_header_closes_when_injected_clock_reaches_5_seconds() {
    let gateway = ListeningGateway::start().await;
    let mut stalled = gateway.connect().await;
    stalled
        .write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    gateway.clock.until_sleeping(1).await;
    gateway.clock.advance(Duration::from_secs(4));
    tokio::task::yield_now().await;
    let mut byte = [0; 1];
    assert_eq!(
        stalled.try_read(&mut byte).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    gateway.clock.advance(Duration::from_secs(2));
    assert_eq!(stalled.read(&mut byte).await.unwrap(), 0);
    gateway.stop().await;
}
