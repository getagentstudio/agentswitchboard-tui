#![expect(clippy::disallowed_methods, reason = "T-0368")]
//! The one page route and the one search route over the real Unix socket (`M14`, `R16`, `R30`,
//! `R34`-`R37`), through the public `GatewayServer`.

#[path = "../../src/clock_tracker_test.rs"]
mod clock_tracker;
use clock_tracker::TrackedClock;
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use agentstudio_gateway::{
    fixture::{
        fixture_script::ReadTiming,
        fixture_session_source::{FixtureSessionSource, fixture_target},
    },
    session::{copy_cache::CopyLimits, page_service::ReadLimits},
    unix_http::unix_gateway_server::{GatewayError, GatewayServer},
};
use agentstudio_gateway_contract::observation_records::{
    OrderedRecord, RawRouterItem, TranscriptEvent,
};
use serde_json::{Value, json, value::RawValue};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time,
};
use tokio_util::sync::CancellationToken;

/// The most any causal wait may take before the test fails; it never decides a pass.
const FAILURE_DEADLINE: Duration = Duration::from_secs(10);

fn raw(json: String) -> RawRouterItem {
    RawRouterItem::from_raw(RawValue::from_string(json).unwrap())
}

fn user_item(id: &str, order: u64, text: &str) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"user","body":{{"kind":"message","sender":"","text":{{"cut":false,"text":"{text}"}}}}}}}}"#
    ))
}

fn assistant_item(
    id: &str,
    order: u64,
    group: &str,
    group_order: u64,
    text: &str,
) -> RawRouterItem {
    raw(format!(
        r#"{{"id":"{id}","turn":"t","order":"{order}","firstSeenAtMs":1700000000000,"body":{{"kind":"assistant","group":{{"id":"{group}","order":"{group_order}"}},"body":{{"kind":"message","text":{{"cut":false,"text":"{text}"}}}}}}}}"#
    ))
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

async fn serve(source: Arc<FixtureSessionSource>, limits: CopyLimits) -> Running {
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.path().join("gateway.sock");
    let stop = CancellationToken::new();
    let read_limits = ReadLimits {
        copy: limits,
        ..ReadLimits::CANDIDATE
    };
    let server =
        GatewayServer::bind_with_read_limits(&socket, source, fixture_target(), read_limits)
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

fn request(tool: &str, arguments: &Value) -> Vec<u8> {
    let body = json!({
        "jsonrpc": "2.0", "id": tool, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments }
    })
    .to_string();
    format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

async fn call_raw(socket: &Path, tool: &str, arguments: &Value) -> String {
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(&request(tool, arguments)).await.unwrap();
    let mut raw = String::new();
    time::timeout(FAILURE_DEADLINE, peer.read_to_string(&mut raw))
        .await
        .unwrap()
        .unwrap();
    raw
}

async fn call(socket: &Path, tool: &str, arguments: Value) -> Value {
    let raw = call_raw(socket, tool, &arguments).await;
    assert!(raw.starts_with("HTTP/1.1 200 OK"), "{raw}");
    let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    body["result"]["structuredContent"].clone()
}

async fn stats(socket: &Path) -> Value {
    call(socket, "gateway_stats", json!({})).await
}

/// Ask the Gateway's counters until `counter` reads `value`: each ask is a real socket round
/// trip that lets the server run, so the wait follows the server, not a clock.
async fn until_counter(socket: &Path, counter: &str, value: u64) {
    time::timeout(FAILURE_DEADLINE, async {
        while stats(socket).await[counter] != value {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{counter} never reached {value}"));
}

/// A causal wait on the source's clock, failing (never passing) at the deadline.
async fn until_sleeping(clock: &TrackedClock, count: usize) {
    time::timeout(FAILURE_DEADLINE, clock.until_sleeping(count))
        .await
        .unwrap_or_else(|_| panic!("never {count} reads held"));
}

fn page_args(selector: Value, messages: u32) -> Value {
    json!({
        "target": fixture_target(),
        "selector": selector,
        "messageLimit": messages,
        "maxBytes": 4_194_304
    })
}

fn message_ids(reply: &Value) -> Vec<Vec<String>> {
    reply["page"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| {
            message["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

fn source_with(items: Vec<RawRouterItem>) -> FixtureSessionSource {
    FixtureSessionSource::from_records(
        1,
        items
            .into_iter()
            .zip(100_u64..)
            .map(|(item, sequence)| OrderedRecord {
                sequence,
                event: TranscriptEvent::SessionItem { item },
            })
            .collect(),
    )
}

/// Recorded turns whose page reads are held `delay_ms` on a clock only the test advances.
fn held_recorded_turns(clock: &TrackedClock, delay_ms: u64) -> Arc<FixtureSessionSource> {
    Arc::new(FixtureSessionSource::recorded_turns().unwrap().with_timing(
        ReadTiming {
            page_read_delay_ms: delay_ms,
            ..ReadTiming::default()
        },
        Arc::new(clock.clone()),
    ))
}

#[tokio::test]
async fn pages_recorded_turns_in_whole_messages_under_one_pin_until_exhausted() {
    let source = Arc::new(FixtureSessionSource::recorded_turns().unwrap());
    let running = serve(source, CopyLimits::CANDIDATE).await;
    let newest = call(
        &running.socket,
        "session_read_page",
        page_args(json!({"kind": "newest"}), 2),
    )
    .await;
    assert_eq!(newest["kind"], "ok");
    let pin = newest["page"]["pinId"].as_str().unwrap().to_owned();
    let mut pages = vec![message_ids(&newest)];
    assert_eq!(pages[0][1].len(), 4, "the antigravity group arrives whole");
    let mut older = newest["page"]["older"].clone();
    while older["kind"] == "more" {
        let reply = call(
            &running.socket,
            "session_read_page",
            page_args(
                json!({"kind": "olderThan", "pinId": pin, "before": older["from"]}),
                2,
            ),
        )
        .await;
        assert_eq!(reply["page"]["pinId"], pin.as_str());
        pages.push(message_ids(&reply));
        older = reply["page"]["older"].clone();
    }
    let messages: Vec<Vec<String>> = pages.iter().rev().flatten().cloned().collect();
    assert_eq!(messages.len(), 6);
    assert_eq!(messages.iter().flatten().count(), 14);
    assert_eq!(
        messages[1],
        vec![
            "item_claude_think_1",
            "item_claude_shell_1",
            "item_claude_read_empty_1",
            "item_claude_msg_1"
        ]
    );
    let counters = stats(&running.socket).await;
    assert_eq!(counters["pageRequestsTotal"], 3);
    assert!(counters["sourceReadsTotal"].as_u64().unwrap() >= 1);
    assert_eq!(counters["activeSlots"], 0);
    running.shut().await;
}

#[tokio::test]
async fn serves_a_384_kib_single_item_page_whole_and_refuses_a_larger_than_budget_group() {
    let prefix_len = user_item("big", 1, "").byte_len();
    let big = user_item("big", 1, &"a".repeat(384 * 1024 - prefix_len));
    assert_eq!(big.byte_len(), 384 * 1024);
    let expected = big.as_str().to_owned();
    let running = serve(Arc::new(source_with(vec![big])), CopyLimits::CANDIDATE).await;
    let raw = call_raw(
        &running.socket,
        "session_read_page",
        &page_args(json!({"kind": "newest"}), 20),
    )
    .await;
    let body = raw.split("\r\n\r\n").nth(1).unwrap();
    // The item travels byte-for-byte as one whole message.
    assert!(body.contains(&format!("\"messages\":[{{\"items\":[{expected}]}}]")));
    let reply: Value = serde_json::from_str(body).unwrap();
    assert_eq!(reply["result"]["structuredContent"]["kind"], "ok");
    running.shut().await;

    let chunk = "x".repeat(1024 * 1024);
    let group: Vec<_> = (0..5)
        .map(|index| assistant_item(&format!("a{index}"), 10 + index, "g", 10, &chunk))
        .collect();
    let running = serve(Arc::new(source_with(group)), CopyLimits::CANDIDATE).await;
    let raw = call_raw(
        &running.socket,
        "session_read_page",
        &page_args(json!({"kind": "newest"}), 20),
    )
    .await;
    assert!(raw.contains("\"kind\":\"messageTooLarge\""), "{raw}");
    assert!(
        !raw.contains("\"items\""),
        "zero visible prefix of the oversized group"
    );
    running.shut().await;
}

#[tokio::test]
async fn refuses_out_of_scope_targets_and_message_limits_past_each_selector_ceiling() {
    let running = serve(
        Arc::new(FixtureSessionSource::recorded_turns().unwrap()),
        CopyLimits::CANDIDATE,
    )
    .await;
    let mut other = page_args(json!({"kind": "newest"}), 20);
    other["target"]["sessionId"] = json!("ses_other");
    let raw = call_raw(&running.socket, "session_read_page", &other).await;
    assert!(raw.starts_with("HTTP/1.1 403"), "{raw}");
    let raw = call_raw(
        &running.socket,
        "session_read_page",
        &page_args(json!({"kind": "newest"}), 201),
    )
    .await;
    assert!(
        raw.starts_with("HTTP/1.1 400"),
        "ordinary pages stop at 200: {raw}"
    );
    let hit = json!({"historyId": "history-1", "itemId": "item_claude_user_1", "place": "1", "revision": "9007199254740992"});
    let through = |messages| page_args(json!({"kind": "newestThroughHit", "hit": hit}), messages);
    let reply = call(&running.socket, "session_read_page", through(600)).await;
    assert_eq!(reply["page"]["hitDepth"], 6);
    let raw = call_raw(&running.socket, "session_read_page", &through(601)).await;
    assert!(
        raw.starts_with("HTTP/1.1 400"),
        "search-open stops at 600: {raw}"
    );
    let wrong_scope = json!({"scope": {"kind": "workspace", "endpoint": {"serviceId": FIXTURE_OTHER_SERVICE, "endpointId": "claude-local"}}, "words": "x", "limit": 5});
    let raw = call_raw(&running.socket, "session_search", &wrong_scope).await;
    assert!(raw.starts_with("HTTP/1.1 403"), "{raw}");
    running.shut().await;
}

const FIXTURE_OTHER_SERVICE: &str = "00000000-0000-4000-8000-000000000002";

#[tokio::test]
async fn hit_depth_past_the_search_open_limit_is_refused_as_too_deep() {
    let items: Vec<_> = (1..=8)
        .map(|place| user_item(&format!("u{place}"), place, "m"))
        .collect();
    let running = serve(Arc::new(source_with(items)), CopyLimits::CANDIDATE).await;
    let hit = json!({"historyId": "history-1", "itemId": "u2", "place": "2", "revision": "101"});
    let reply = call(
        &running.socket,
        "session_read_page",
        page_args(json!({"kind": "newestThroughHit", "hit": hit}), 6),
    )
    .await;
    assert_eq!(reply["kind"], "hitTooDeep", "u2 sits 7 deep");
    let reply = call(
        &running.socket,
        "session_read_page",
        page_args(json!({"kind": "newestThroughHit", "hit": hit}), 7),
    )
    .await;
    assert_eq!(reply["page"]["hitDepth"], 7);
    assert_eq!(reply["page"]["messages"].as_array().unwrap().len(), 7);
    running.shut().await;
}

#[tokio::test]
async fn client_going_away_cancels_the_held_source_read_and_frees_its_slot() {
    let clock = TrackedClock::default();
    let source = held_recorded_turns(&clock, 10_000);
    let running = serve(source.clone(), CopyLimits::CANDIDATE).await;
    let mut peer = tokio::net::UnixStream::connect(&running.socket)
        .await
        .unwrap();
    peer.write_all(&request(
        "session_read_page",
        &page_args(json!({"kind": "newest"}), 20),
    ))
    .await
    .unwrap();
    until_sleeping(&clock, 1).await;
    assert_eq!(stats(&running.socket).await["activeSlots"], 1);

    drop(peer);

    until_sleeping(&clock, 0).await;
    let counters = stats(&running.socket).await;
    assert_eq!(counters["sourceCancelsTotal"], 1);
    assert_eq!(counters["activeSlots"], 0);
    assert_eq!(counters["copyBytesCurrent"], 0);
    assert_eq!(source.read_counts(), (1, 1));
    running.shut().await;
}

#[tokio::test]
async fn search_waits_for_a_slot_while_three_page_reads_hold_all_slots() {
    let clock = TrackedClock::default();
    let source = held_recorded_turns(&clock, 700);
    let running = serve(source.clone(), CopyLimits::CANDIDATE).await;
    let pages: Vec<_> = (0..3)
        .map(|_| {
            let socket = running.socket.clone();
            tokio::spawn(async move {
                call(
                    &socket,
                    "session_read_page",
                    page_args(json!({"kind": "newest"}), 1),
                )
                .await
            })
        })
        .collect();
    until_sleeping(&clock, 3).await;
    assert_eq!(stats(&running.socket).await["activeSlots"], 3);
    let search = {
        let socket = running.socket.clone();
        tokio::spawn(async move {
            call(
                &socket,
                "session_search",
                json!({"scope": {"kind": "workspace", "endpoint": fixture_target().endpoint}, "words": "gateway", "limit": 5}),
            )
            .await
        })
    };
    // Counted on arrival; a free slot would have started its source search in the same step.
    until_counter(&running.socket, "searchRequestsTotal", 1).await;
    assert_eq!(
        source.read_counts().0,
        3,
        "the search reached the source past held slots"
    );
    assert!(!search.is_finished());

    clock.advance(Duration::from_millis(700));

    let search = search.await.unwrap();
    assert!(!search["hits"].as_array().unwrap().is_empty());
    for page in pages {
        page.await.unwrap();
    }
    let counters = stats(&running.socket).await;
    assert_eq!(counters["searchRequestsTotal"], 1);
    assert_eq!(counters["activeSlots"], 0);
    assert_eq!(source.read_counts(), (4, 0));
    running.shut().await;
}

/// Hold an observation (attachment) open on the socket so live items reach the copy.
async fn attach(socket: &Path) -> tokio::net::UnixStream {
    let body = json!({
        "jsonrpc": "2.0", "id": "attach", "method": "tools/call",
        "params": { "name": "events_observe", "arguments": { "target": fixture_target(), "timeoutSeconds": 60, "maxEvents": 4096, "maxBytes": 1_048_576 } }
    })
    .to_string();
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(
        format!(
            "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut seen = Vec::new();
    let mut chunk = vec![0_u8; 65_536];
    time::timeout(FAILURE_DEADLINE, async {
        while !String::from_utf8_lossy(&seen).contains("event: snapshotEnd") {
            let read = peer.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            seen.extend_from_slice(chunk.get(..read).unwrap());
        }
    })
    .await
    .unwrap();
    peer
}

fn edited_user(id: &str, place: u64, text: &str) -> Box<RawValue> {
    RawValue::from_string(user_item(id, place, text).as_str().to_owned()).unwrap()
}

#[tokio::test]
async fn unloaded_item_change_reaches_the_older_page_that_later_carries_it() {
    // More items than one source read overreads, so u1 is neither on screen nor in the copy.
    let items: Vec<_> = (1..=80)
        .map(|place| user_item(&format!("u{place}"), place, "saved"))
        .collect();
    let source = Arc::new(source_with(items));
    let running = serve(source.clone(), CopyLimits::CANDIDATE).await;
    let attachment = attach(&running.socket).await;
    let newest = call(
        &running.socket,
        "session_read_page",
        page_args(json!({"kind": "newest"}), 2),
    )
    .await;
    let pin = newest["page"]["pinId"].as_str().unwrap().to_owned();
    // u1 is far below the loaded range; it changes live after the pin.
    source
        .append_session_item(1, edited_user("u1", 1, "edited while unloaded"))
        .unwrap();
    until_counter(&running.socket, "unloadedChangesCurrent", 1).await;
    let older = call(
        &running.socket,
        "session_read_page",
        page_args(
            json!({"kind": "olderThan", "pinId": pin, "before": newest["page"]["older"]["from"]}),
            200,
        ),
    )
    .await;
    let first = &older["page"]["messages"][0]["items"][0];
    assert_eq!(first["id"], "u1");
    assert_eq!(
        first["body"]["body"]["text"]["text"], "edited while unloaded",
        "a drop-unloaded-update build would show the saved body here"
    );
    assert_eq!(stats(&running.socket).await["unloadedChangesCurrent"], 0);
    drop(attachment);
    running.shut().await;
}

#[tokio::test]
async fn too_many_unloaded_changes_mark_the_range_dirty_and_the_old_pin_must_start_again() {
    let items: Vec<_> = (1..=80)
        .map(|place| user_item(&format!("u{place}"), place, "saved"))
        .collect();
    let source = Arc::new(source_with(items));
    let limits = CopyLimits {
        unloaded_changes: 2,
        ..CopyLimits::CANDIDATE
    };
    let running = serve(source.clone(), limits).await;
    let attachment = attach(&running.socket).await;
    let newest = call(
        &running.socket,
        "session_read_page",
        page_args(json!({"kind": "newest"}), 2),
    )
    .await;
    for place in 1..=3 {
        source
            .append_session_item(1, edited_user(&format!("u{place}"), place, "edited"))
            .unwrap();
    }
    until_counter(&running.socket, "dirtyRangesMarkedTotal", 1).await;
    let reply = call(
        &running.socket,
        "session_read_page",
        page_args(
            json!({"kind": "olderThan", "pinId": newest["page"]["pinId"], "before": newest["page"]["older"]["from"]}),
            20,
        ),
    )
    .await;
    assert_eq!(reply["kind"], "startAgain");
    assert_eq!(reply["reason"], "rangeDirty");
    drop(attachment);
    running.shut().await;
}

#[tokio::test]
async fn closing_the_attachment_drops_the_session_copy_at_once() {
    let items: Vec<_> = (1..=30)
        .map(|place| user_item(&format!("u{place}"), place, "overread"))
        .collect();
    let running = serve(Arc::new(source_with(items)), CopyLimits::CANDIDATE).await;
    let attachment = attach(&running.socket).await;
    call(
        &running.socket,
        "session_read_page",
        page_args(json!({"kind": "newest"}), 2),
    )
    .await;
    let held = stats(&running.socket).await;
    assert!(held["copyBytesCurrent"].as_u64().unwrap() > 0, "{held}");
    assert_eq!(held["sessionsCached"], 1);
    drop(attachment);
    until_counter(&running.socket, "copyBytesCurrent", 0).await;
    assert_eq!(stats(&running.socket).await["sessionsCached"], 0);
    running.shut().await;
}
