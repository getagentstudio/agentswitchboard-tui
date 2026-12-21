use super::*;
use crate::clock_tracker::TrackedClock;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

struct ListeningGateway {
    _directory: tempfile::TempDir,
    socket: PathBuf,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), GatewayError>>,
    clock: TrackedClock,
}

impl ListeningGateway {
    async fn start() -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.path().join("limits.sock");
        let clock = TrackedClock::default();
        let server = GatewayServer::bind(
            &socket,
            Arc::new(FixtureSessionSource::default()),
            fixture_target(),
        )
        .await
        .unwrap()
        .with_fixture_peer()
        .with_clock(Arc::new(clock.clone()));

        let stop = CancellationToken::new();
        let task = tokio::spawn(server.serve(stop.clone()));
        Self {
            _directory: directory,
            socket,
            stop,
            task,
            clock,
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

    gateway.clock.until_sleeping(16).await;
    drop(held.pop().unwrap());
    // Wait for server-side body retirement, then exercise admission through HTTP again.
    gateway.clock.until_sleeping(15).await;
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

async fn post(gateway: &ListeningGateway, body: &str, length: usize) -> String {
    let mut peer = gateway.connect().await;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {length}\r\n\r\n{body}"
    );
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    peer.read_to_string(&mut reply).await.unwrap();
    reply
}
#[tokio::test]
async fn socket_and_in_process_dispatch_preserve_scope_and_frame_precedence() {
    use agentstudio_gateway_contract::local_gateway_wire::RequestId;
    use serde_json::{Value, json};
    let gateway = ListeningGateway::start().await;
    let service = GatewayService::new(
        Arc::new(FixtureSessionSource::default()),
        GatewayScope::Single(fixture_target()),
        ReadLimits::CANDIDATE,
        Arc::new(gateway.clock.clone()),
    );
    let mut other = fixture_target();
    other.session_id = "outside".into();
    let observe = |target: SessionRef| json!({"target":target,"timeoutSeconds":60,"maxBytes":512,"maxEvents":1});
    for (name, args, status) in [
        (
            "provider_session_inspect",
            json!({"target":fixture_target()}),
            200,
        ),
        ("session_create", json!({}), 403),
        ("events_observe", observe(other), 403),
        ("events_observe", observe(fixture_target()), 400),
        (
            "session_focus",
            json!({"target":fixture_target(),"switchNumber":0}),
            400,
        ),
        (
            "gateway_stats",
            json!({"extra":"a".repeat(REQUEST_BYTES)}),
            413,
        ),
        (
            "session_command_submit",
            json!({"extra":"a".repeat(REQUEST_BYTES)}),
            400,
        ),
        ("unknown", json!({}), 403),
    ] {
        let body = json!({
         "jsonrpc": "2.0", "id": 7, "method": "tools/call",
         "params": { "name": name, "arguments": args }
        })
        .to_string();
        let reply = post(&gateway, &body, body.len()).await;
        assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{name}");
        let wire: Value = serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
        let call = GatewayToolCall {
            id: RequestId::Integer(7),
            tool_name: name.to_owned(),
            raw_arguments: serde_json::value::to_raw_value(&args).unwrap(),
            raw_request_bytes: body.len(),
            accepts_event_stream: false,
        };
        match service
            .dispatch_tool_call(call, CancellationToken::new())
            .await
        {
            GatewayCallOutcome::UnaryJson { body } => {
                assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), wire)
            }
            GatewayCallOutcome::Refusal(code) => {
                assert_eq!(json!(code), wire["envelopeError"]["code"])
            }
            GatewayCallOutcome::Observation(_) => panic!("stream admitted without Accept"),
        }
    }
    for (body, length) in [
        ("!".repeat(REQUEST_BYTES + 1), REQUEST_BYTES + 1),
        (String::new(), COMMAND_REQUEST_BYTES + 1),
    ] {
        let reply = post(&gateway, &body, length).await;
        assert!(reply.starts_with("HTTP/1.1 413 "));
        assert!(reply.contains("\"code\":\"frameTooLarge\""));
    }
    gateway.stop().await;
}
#[tokio::test]
async fn body_deadline_is_five_seconds_after_headers() {
    let gateway = ListeningGateway::start().await;
    let mut peer = gateway.connect().await;
    peer.write_all(b"POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: 42\r\nExpect: 100-continue\r\n\r\n").await.unwrap();
    // Hyper sends 100 only when dispatch polls the body. The header timer no longer owns this wait.
    let mut accepted = [0; 25];
    peer.read_exact(&mut accepted).await.unwrap();
    assert_eq!(&accepted, b"HTTP/1.1 100 Continue\r\n\r\n");
    gateway.clock.until_sleeping(1).await;
    gateway.clock.advance(Duration::from_millis(4999));
    tokio::task::yield_now().await;
    assert_eq!(
        peer.try_read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    gateway.clock.advance(Duration::from_millis(1));
    let mut reply = String::new();
    peer.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 400 ") && reply.contains("\"code\":\"invalidFrame\""));
    gateway.stop().await;
}
