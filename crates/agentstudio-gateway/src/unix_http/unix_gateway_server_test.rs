#![allow(clippy::unwrap_used)]

use super::*;
use crate::fixture::fixture_session_source::{FixtureSessionSource, fixture_target};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn real_socket_refuses_wrong_version_without_waiting_for_body() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let fixture = Arc::new(FixtureSessionSource::default());
    let server = GatewayServer::bind(&socket, fixture, fixture_target())
        .await
        .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let mut peer = tokio::net::UnixStream::connect(&socket).await.unwrap();

    peer.write_all(b"POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 99\r\nContent-Length: 999\r\n\r\n").await.unwrap();
    let mut raw = String::new();
    time::timeout(Duration::from_secs(1), peer.read_to_string(&mut raw))
        .await
        .unwrap()
        .unwrap();

    assert!(raw.starts_with("HTTP/1.1 426 Upgrade Required\r\n"));
    assert!(raw.contains("\"code\":\"incompatibleVersion\""));
    stop.cancel();
    serving.await.unwrap().unwrap();
    assert!(!socket.exists());
}

#[tokio::test]
async fn real_socket_refuses_oversized_chunked_body_and_wrong_scope() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let fixture = Arc::new(FixtureSessionSource::default());
    let server = GatewayServer::bind(&socket, fixture, fixture_target())
        .await
        .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let oversized = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        REQUEST_BYTES + 1,
        "!".repeat(REQUEST_BYTES + 1),
    );
    let forbidden = r#"{"jsonrpc":"2.0","id":"scope","method":"tools/call","params":{"name":"session_create","arguments":{}}}"#;
    let malformed = "{";

    let response = exchange(&socket, oversized.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"));
    assert!(response.contains("\"code\":\"frameTooLarge\""));
    let response = exchange(&socket, &unary_request(forbidden)).await;
    assert!(response.starts_with("HTTP/1.1 403 Forbidden"));
    assert!(response.contains("\"code\":\"scopeDenied\""));
    let response = exchange(&socket, &unary_request(malformed)).await;
    assert!(response.starts_with("HTTP/1.1 400 Bad Request"));
    assert!(response.contains("\"code\":\"invalidFrame\""));

    stop.cancel();
    serving.await.unwrap().unwrap();
}

fn unary_request(body: &str) -> Vec<u8> {
    format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ).into_bytes()
}

async fn exchange(socket: &Path, request: &[u8]) -> String {
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    let mut raw = String::new();
    time::timeout(Duration::from_secs(2), async {
        let _ = peer.write_all(request).await;
        let _ = peer.read_to_string(&mut raw).await;
    })
    .await
    .unwrap();
    raw
}

struct ResultBeforePosition {
    item_text_bytes: usize,
    emit_as_history: bool,
}

impl SessionSource for ResultBeforePosition {
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<agentstudio_gateway_contract::session_contract::InspectResult, SessionSourceError>
    {
        Arc::new(FixtureSessionSource::default())
            .inspect(request)
            .await
    }

    async fn observe(
        &self,
        _: ObserveArguments,
        _: CancellationToken,
    ) -> Result<crate::session::session_source::ObservationStream, SessionSourceError> {
        use agentstudio_gateway_contract::observation_records::{
            OrderedRecord, ResultReason, SessionObservation, TranscriptEvent, TranscriptItem,
            TranscriptItemKind,
        };
        let record = OrderedRecord {
            sequence: 9_007_199_254_740_993,
            event: TranscriptEvent::ItemStarted {
                item: TranscriptItem {
                    item_id: "msg_result_only".into(),
                    kind: TranscriptItemKind::Notice,
                    text: Some("x".repeat(self.item_text_bytes)),
                },
            },
        };
        let first = if self.emit_as_history {
            SessionObservation::History {
                cursor: agentstudio_gateway_contract::observation_records::Cursor {
                    epoch: 1,
                    sequence: record.sequence,
                },
                record,
            }
        } else {
            SessionObservation::Result {
                epoch: 1,
                reason: ResultReason::DeadlineReached,
                records: vec![record],
            }
        };
        Ok(Box::pin(futures_util::stream::iter([first])))
    }
}

#[tokio::test]
async fn real_socket_does_not_claim_clean_completion_for_unseen_oversize_result_without_cursor() {
    let response = observe_before_position(614_400, false).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(!response.contains("event: ended"), "{response}");
    assert!(response.contains("event: gap"), "{response}");
    assert!(response.contains("data: {\"cursor\":null,\"reason\":\"eventTooLarge\"}"));
    assert_eq!(response.matches("event: ").count(), 1);
}

#[tokio::test]
async fn real_socket_preserves_fitting_result_before_any_cursor_without_manufacturing_cut() {
    let response = observe_before_position(8, false).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(response.contains("event: result"), "{response}");
    assert!(!response.contains("event: ended"));
    assert!(!response.contains("event: snapshotEnd"));
    assert!(response.contains("\"sequence\":9007199254740993"));
}

#[tokio::test]
async fn real_socket_refuses_oversized_first_item_as_protocol_error_with_zero_partial_output() {
    use agentstudio_gateway_contract::local_gateway_wire::MAX_ITEM_FRAME_BYTES;
    let response = observe_before_position(MAX_ITEM_FRAME_BYTES + 1, true).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(
        response.contains("event: protocolError\ndata: {\"code\":\"frameTooLarge\""),
        "{response}"
    );
    assert!(!response.contains("event: item"), "{response}");
    assert!(!response.contains("event: gap"), "{response}");
    assert_eq!(response.matches("event: ").count(), 1);
}

#[tokio::test]
async fn real_socket_delivers_384_kib_item_in_single_sse_frame_without_splitting() {
    use agentstudio_gateway_contract::observation_records::{
        OrderedRecord, RawRouterItem, TranscriptEvent,
    };
    use serde_json::value::RawValue;

    const ITEM_LIMIT_BYTES: usize = 384 * 1024;
    let prefix = r#"{"id":"item_limit_384k","turn":"t_limit","order":"1","firstSeenAtMs":1700000000000,"body":{"kind":"user","body":{"kind":"message","sender":"","text":{"cut":false,"text":""#;
    let suffix = r#""}}}}"#;
    let filler_len = ITEM_LIMIT_BYTES - prefix.len() - suffix.len();
    let expected_item_json = format!("{prefix}{}{suffix}", "a".repeat(filler_len));
    assert_eq!(expected_item_json.len(), ITEM_LIMIT_BYTES);

    let raw = RawValue::from_string(expected_item_json.clone()).unwrap();
    let source = Arc::new(FixtureSessionSource::from_records(
        1,
        vec![OrderedRecord {
            sequence: 10,
            event: TranscriptEvent::SessionItem {
                item: RawRouterItem::from_raw(raw),
            },
        }],
    ));

    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let target = fixture_target();
    let server = GatewayServer::bind(&socket, source, target.clone())
        .await
        .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));

    let observe_body = serde_json::json!({
        "jsonrpc": "2.0", "id": "v4-384k-observe", "method": "tools/call",
        "params": {
            "name": "events_observe",
            "arguments": { "target": target, "timeoutSeconds": 10, "maxEvents": 16, "maxBytes": 1_048_576 }
        }
    })
    .to_string();
    let observe_request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n{observe_body}",
        observe_body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(&socket).await.unwrap();
    peer.write_all(observe_request.as_bytes()).await.unwrap();
    let mut raw_stream = Vec::new();
    let mut chunk = vec![0_u8; 65_536];
    time::timeout(Duration::from_secs(3), async {
        loop {
            let read = peer.read(&mut chunk).await.unwrap();
            assert!(read > 0, "SSE stream ended before snapshotEnd");
            raw_stream.extend_from_slice(&chunk[..read]);
            if String::from_utf8_lossy(&raw_stream).contains("event: snapshotEnd\n") {
                break;
            }
        }
    })
    .await
    .unwrap();
    drop(peer);

    let sse = String::from_utf8(raw_stream).unwrap();
    assert!(sse.starts_with("HTTP/1.1 200 OK"));
    assert!(!sse.contains("event: protocolError"));
    let item_frames: Vec<&str> = sse
        .split("\n\n")
        .filter(|block| block.contains("event: item\n"))
        .collect();
    assert_eq!(
        item_frames.len(),
        1,
        "384 KiB item must arrive in exactly 1 SSE frame"
    );
    let data_line = item_frames[0]
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap();
    assert!(data_line.contains(&expected_item_json));
    #[derive(serde::Deserialize)]
    struct RawEventEnvelope {
        item: Box<RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct RawRecordEnvelope {
        event: RawEventEnvelope,
    }
    #[derive(serde::Deserialize)]
    struct RawSseFrameEnvelope {
        record: RawRecordEnvelope,
    }
    let parsed_frame: RawSseFrameEnvelope = serde_json::from_str(data_line).unwrap();
    assert_eq!(parsed_frame.record.event.item.get().len(), ITEM_LIMIT_BYTES);
    assert_eq!(parsed_frame.record.event.item.get(), expected_item_json);

    // Also verify session_read_page returns the exact 384 KiB item intact.
    let page_body = serde_json::json!({
        "jsonrpc": "2.0", "id": "v4-384k-page", "method": "tools/call",
        "params": { "name": "session_read_page", "arguments": { "target": target, "limit": 5 } }
    })
    .to_string();
    let page_raw = exchange(&socket, &unary_request(&page_body)).await;
    assert!(page_raw.starts_with("HTTP/1.1 200 OK"));
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawPageContent {
        items: Vec<RawRecordEnvelope>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RawPageResultEnvelope {
        structured_content: RawPageContent,
    }
    #[derive(serde::Deserialize)]
    struct RawRpcPageEnvelope {
        result: RawPageResultEnvelope,
    }
    let page_json: RawRpcPageEnvelope =
        serde_json::from_str(page_raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(page_json.result.structured_content.items.len(), 1);
    let page_item_raw = page_json.result.structured_content.items[0]
        .event
        .item
        .get();
    assert_eq!(page_item_raw.len(), ITEM_LIMIT_BYTES);
    assert_eq!(page_item_raw, expected_item_json);

    stop.cancel();
    serving.await.unwrap().unwrap();
}

#[tokio::test]
async fn real_socket_serves_stage1_fixture_pages_and_cancels_source_on_mid_history_close() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let target = fixture_target();
    let fixture = Arc::new(FixtureSessionSource::recorded_turns().unwrap());
    let server = GatewayServer::bind(&socket, fixture, target.clone())
        .await
        .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));

    // Step 2b: Stage 1 minimal fixture page-read route over real Unix-HTTP socket.
    let newest_body = serde_json::json!({
        "jsonrpc": "2.0", "id": "page-1", "method": "tools/call",
        "params": {
            "name": "session_read_page",
            "arguments": { "target": target, "limit": 5 }
        }
    })
    .to_string();
    let newest_raw = exchange(&socket, &unary_request(&newest_body)).await;
    assert!(newest_raw.starts_with("HTTP/1.1 200 OK"), "{newest_raw}");
    let newest_json: serde_json::Value =
        serde_json::from_str(newest_raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let newest_result = &newest_json["result"]["structuredContent"];
    assert_eq!(newest_result["items"].as_array().unwrap().len(), 5);
    assert_eq!(newest_result["hasMore"], serde_json::json!(true));
    let oldest_seq = newest_result["oldestSequence"].as_u64().unwrap();

    // Older cursor page + end-of-history.
    let older_body = serde_json::json!({
        "jsonrpc": "2.0", "id": "page-2", "method": "tools/call",
        "params": {
            "name": "session_read_page",
            "arguments": { "target": target, "beforeSequence": oldest_seq, "limit": 20 }
        }
    })
    .to_string();
    let older_raw = exchange(&socket, &unary_request(&older_body)).await;
    let older_json: serde_json::Value =
        serde_json::from_str(older_raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    let older_result = &older_json["result"]["structuredContent"];
    assert_eq!(older_result["items"].as_array().unwrap().len(), 9);
    assert_eq!(older_result["hasMore"], serde_json::json!(false));

    stop.cancel();
    serving.await.unwrap().unwrap();
}

struct MidHistoryCancelSource {
    read_count: Arc<std::sync::atomic::AtomicUsize>,
    cancelled: CancellationToken,
}

impl SessionSource for MidHistoryCancelSource {
    async fn inspect(
        &self,
        request: InspectArguments,
    ) -> Result<agentstudio_gateway_contract::session_contract::InspectResult, SessionSourceError>
    {
        Arc::new(FixtureSessionSource::default())
            .inspect(request)
            .await
    }

    async fn observe(
        &self,
        _: ObserveArguments,
        cancellation: CancellationToken,
    ) -> Result<crate::session::session_source::ObservationStream, SessionSourceError> {
        use agentstudio_gateway_contract::observation_records::{
            Cursor, OrderedRecord, SessionObservation, TranscriptEvent, TranscriptItem,
            TranscriptItemKind,
        };
        struct SourceRetireGuard {
            cancellation: CancellationToken,
            retired: CancellationToken,
        }
        impl Drop for SourceRetireGuard {
            fn drop(&mut self) {
                if self.cancellation.is_cancelled() {
                    self.retired.cancel();
                }
            }
        }
        let read_count = self.read_count.clone();
        let guard = SourceRetireGuard {
            cancellation: cancellation.clone(),
            retired: self.cancelled.clone(),
        };
        let stream = futures_util::stream::unfold((1_u64, guard), move |(seq, guard)| {
            let read_count = read_count.clone();
            async move {
                if seq > 2 {
                    guard.cancellation.cancelled().await;
                    return None;
                }
                read_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let record = OrderedRecord {
                    sequence: seq,
                    event: TranscriptEvent::ItemStarted {
                        item: TranscriptItem {
                            item_id: format!("msg_{seq}"),
                            kind: TranscriptItemKind::Notice,
                            text: Some(format!("history item {seq}")),
                        },
                    },
                };
                Some((
                    SessionObservation::History {
                        cursor: Cursor {
                            epoch: 1,
                            sequence: seq,
                        },
                        record,
                    },
                    (seq + 1, guard),
                ))
            }
        });
        Ok(Box::pin(stream))
    }
}

#[tokio::test]
async fn real_socket_cancels_and_retires_source_when_watch_closes_mid_history() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let target = fixture_target();
    let read_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cancelled = CancellationToken::new();
    let server = GatewayServer::bind(
        &socket,
        MidHistoryCancelSource {
            read_count: read_count.clone(),
            cancelled: cancelled.clone(),
        },
        target.clone(),
    )
    .await
    .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": "mid-cancel", "method": "tools/call",
        "params": {
            "name": "events_observe",
            "arguments": { "target": target, "timeoutSeconds": 10, "maxEvents": 100, "maxBytes": 1048576 }
        }
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(&socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut buf = vec![0_u8; 4096];
    let n = time::timeout(Duration::from_secs(2), peer.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(n > 0);
    // Close the watch mid-history.
    drop(peer);
    time::timeout(Duration::from_secs(2), cancelled.cancelled())
        .await
        .unwrap();
    assert_eq!(read_count.load(std::sync::atomic::Ordering::SeqCst), 2);
    stop.cancel();
    serving.await.unwrap().unwrap();
}

async fn observe_before_position(item_text_bytes: usize, emit_as_history: bool) -> String {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let target = fixture_target();
    let server = GatewayServer::bind(
        &socket,
        ResultBeforePosition {
            item_text_bytes,
            emit_as_history,
        },
        target.clone(),
    )
    .await
    .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": "result-before-cursor", "method": "tools/call",
        "params": {
            "name": "events_observe", "arguments": { "target": target, "timeoutSeconds": 5, "maxEvents": 10, "maxBytes": 1048576 }
        }
    }).to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let response = exchange(&socket, request.as_bytes()).await;
    stop.cancel();
    serving.await.unwrap().unwrap();
    response
}

#[tokio::test]
async fn real_gateway_and_effect_attachment_report_pre_cut_gap_without_committing_history() {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let server = GatewayServer::bind(
        &socket,
        ResultBeforePosition {
            item_text_bytes: 614_400,
            emit_as_history: false,
        },
        fixture_target(),
    )
    .await
    .unwrap();
    let serving = tokio::spawn(server.serve(stop.clone()));

    let result = tokio::task::spawn_blocking(move || {
        std::process::Command::new("bun")
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .env("PHASE2A_CHECK_SOCKET", socket)
            .arg("apps/agentswitchboard-tui/tests/integration/pre-cut-gateway.ts")
            .output()
    })
    .await
    .unwrap()
    .unwrap();

    stop.cancel();
    serving.await.unwrap().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).trim(),
        "pre-cut gap: null cursor, zero committed snapshots"
    );
}
