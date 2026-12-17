//! V9 on a live link (gw/DEL-04): one gateway bound for every session of the
//! far Mac's endpoint (`GatewayServer::bind_for_endpoint`) over its real Unix
//! socket, in front of the real daemon, its Router bridge and the fake
//! `/mcp/session` Router. The screen's switches go in as `session_focus`
//! calls; what the daemon applied is read from its own counters after a page
//! read that follows each switch, so no step waits on a stretch of time.
//!
//! The offer order itself (the new session's bytes ahead of every remaining
//! byte of the old page, and the wrong build that ranks streams once) is read
//! in link-quiche's `v9_switching` e2e, where the source answers at once:
//! here the Router answers over HTTP after the request, so the order of the
//! first bytes depends on the bridge, not on the daemon's ranking.

use std::num::NonZeroUsize;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use agentstudio_daemon::paired_timing::{
    AddedTime, BootstrapPlan, PairedSample, PairedTimingReport, Quantile,
};
use agentstudio_daemon::router_call_shapes::router_request;
use agentstudio_daemon::router_http_client::{
    ReaderSessionId, RouterCredential, RouterHttpClient, RouterReadTool as HttpTool,
};
use agentstudio_gateway::unix_http::unix_gateway_server::GatewayServer;
use agentstudio_link_wire::{RouterCallArguments, RouterReadTool};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use crate::fake_session_router::RouterFaults;
use crate::live_link_scene::{FORTY, LiveLinkScene, QUIET, SceneClock, link_session, target};
use crate::v2_live_link::NEWEST_TWENTY;

/// One gateway for the far Mac's endpoint on a fresh owner-private socket.
struct EndpointGateway {
    socket: PathBuf,
    stop: CancellationToken,
    serving: tokio::task::JoinHandle<()>,
    _directory: tempfile::TempDir,
}

impl EndpointGateway {
    async fn bind(scene: &mut LiveLinkScene) -> Self {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.path().join("gateway.sock");
        let server =
            GatewayServer::bind_for_endpoint(&socket, scene.link_source(), target(FORTY).endpoint)
                .await
                .unwrap()
                .with_fixture_peer();
        let stop = CancellationToken::new();
        let serving = tokio::spawn({
            let stop = stop.clone();
            async move {
                server.serve(stop).await.unwrap();
            }
        });
        Self {
            socket,
            stop,
            serving,
            _directory: directory,
        }
    }

    async fn close(self) {
        self.stop.cancel();
        self.serving.await.unwrap();
    }
}

/// One tool call on its own connection: the status line and the JSON body.
async fn call(socket: &Path, tool: &str, arguments: Value) -> (String, Value) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": tool,
        "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    })
    .to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: gateway\r\nAgentStudio-Wire-Version: 1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut peer = tokio::net::UnixStream::connect(socket).await.unwrap();
    peer.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    peer.read_to_string(&mut raw).await.unwrap();
    let (head, payload) = raw.split_once("\r\n\r\n").unwrap();
    let status = head.lines().next().unwrap().to_owned();
    (status, serde_json::from_str(payload).unwrap_or(Value::Null))
}

fn target_json(name: &str) -> Value {
    serde_json::to_value(target(name)).unwrap()
}

/// The screen's switch to `name`: the gateway's answer (`accepted`, its switch number).
async fn focus(socket: &Path, name: &str, switch_number: u64) -> (bool, u64) {
    let (status, reply) = call(
        socket,
        "session_focus",
        json!({ "target": target_json(name), "switchNumber": switch_number }),
    )
    .await;
    assert_eq!(status, "HTTP/1.1 200 OK", "{reply}");
    let answer = &reply["result"]["structuredContent"];
    (
        answer["accepted"].as_bool().unwrap(),
        answer["currentSwitchNumber"].as_u64().unwrap(),
    )
}

/// The newest 20 messages of `name` through the gateway: how many it held.
async fn newest_page(socket: &Path, name: &str) -> usize {
    let (status, reply) = call(
        socket,
        "session_read_page",
        json!({
            "target": target_json(name),
            "selector": { "kind": "newest" },
            "messageLimit": 20,
            "maxBytes": 512 * 1024,
        }),
    )
    .await;
    assert_eq!(status, "HTTP/1.1 200 OK", "{reply}");
    let page = &reply["result"]["structuredContent"];
    assert_eq!(page["kind"], "ok", "{reply}");
    page["page"]["messages"].as_array().unwrap().len()
}

fn applied_switch(scene: &LiveLinkScene) -> Option<u64> {
    scene.daemon.handle.stats().applied_switch
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v9_one_endpoint_gateway_serves_two_sessions_and_carries_each_switch_to_the_daemon() {
    // Arrange
    let mut scene = LiveLinkScene::start_default().await;
    scene.connect().await;
    let gateway = EndpointGateway::bind(&mut scene).await;
    let socket = gateway.socket.clone();

    // Act: the screen opens on the forty-message session, switches to the quiet one, then a
    // late switch back arrives out of order and the screen reads the other tab behind it.
    let first = focus(&socket, FORTY, 1).await;
    let forty = newest_page(&socket, FORTY).await;
    let applied_first = applied_switch(&scene);
    let second = focus(&socket, QUIET, 2).await;
    let quiet = newest_page(&socket, QUIET).await;
    let applied_second = applied_switch(&scene);
    let late = focus(&socket, FORTY, 1).await;
    let background = newest_page(&socket, FORTY).await;
    let applied_after_late = applied_switch(&scene);
    let (zero_status, _) = call(
        &socket,
        "session_focus",
        json!({ "target": target_json(FORTY), "switchNumber": 0 }),
    )
    .await;
    let mut elsewhere = target(QUIET);
    elsewhere.endpoint.endpoint_id = "another-machine".to_owned();
    let (elsewhere_status, _) = call(
        &socket,
        "session_focus",
        json!({ "target": elsewhere, "switchNumber": 3 }),
    )
    .await;

    // Assert
    assert_eq!((first, forty, applied_first), ((true, 1), 20, Some(1)));
    assert_eq!((second, quiet, applied_second), ((true, 2), 3, Some(2)));
    assert_eq!(late, (false, 2), "a late switch is answered, not taken");
    assert_eq!(background, 20, "the other tab is still read");
    assert_eq!(
        applied_after_late,
        Some(2),
        "the background read carried the screen's switch; the daemon stayed on it"
    );
    assert_eq!(zero_status, "HTTP/1.1 400 Bad Request");
    assert_eq!(elsewhere_status, "HTTP/1.1 403 Forbidden");
    gateway.close().await;
}

const PAIRS: usize = 30;

/// R41's estimator across the real link for a switch: each pair is the same
/// newest page read straight from the Router on this Mac, and a switch plus
/// that page read through the endpoint gateway and the link, timed on the
/// run's one injected clock in whole milliseconds. Estimator only: R41's bar,
/// timed to the screen's store over 1,000 or more pairs on two Macs, stays
/// unknown here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r41_estimator_only_paired_switch_timing_runs_across_the_real_link() {
    // Arrange
    let mut scene = LiveLinkScene::start(RouterFaults::default(), SceneClock::Tokio).await;
    scene.connect().await;
    let gateway = EndpointGateway::bind(&mut scene).await;
    let client = RouterHttpClient::new(scene.router.address);
    let credential = RouterCredential::from_ticket_bytes(scene.ticket().as_bytes()).unwrap();
    let reader = ReaderSessionId::new("paired-switch-on-this-mac".to_owned()).unwrap();
    let local_request = router_request(
        RouterReadTool::Page,
        &RouterCallArguments::new(NEWEST_TWENTY.as_bytes().to_vec()).unwrap(),
        &scene.central.machine_text(),
        &link_session(QUIET),
    )
    .unwrap();
    let plan = BootstrapPlan {
        block_len: NonZeroUsize::new(5).unwrap(),
        resamples: NonZeroUsize::new(200).unwrap(),
        confidence: Quantile::per_mille(950).unwrap(),
        seed: 9,
    };

    // Act: alternate the screen between the two tabs, timing each switch to the quiet one.
    let mut samples = Vec::with_capacity(PAIRS);
    for pair in 0..PAIRS {
        let switch_number = 2 * u64::try_from(pair).unwrap() + 1;
        focus(&gateway.socket, FORTY, switch_number).await;
        let started = scene.clock.now().as_millis();
        let local = client
            .call(HttpTool::Page, &local_request, &credential, &reader)
            .await;
        let local_us = (scene.clock.now().as_millis() - started) * 1000;
        let started = scene.clock.now().as_millis();
        let (accepted, _) = focus(&gateway.socket, QUIET, switch_number + 1).await;
        let shown = newest_page(&gateway.socket, QUIET).await;
        let remote_us = (scene.clock.now().as_millis() - started) * 1000;
        samples.push(match (local, accepted, shown) {
            (Ok(_), true, 3) => PairedSample::Completed {
                local_us,
                remote_us,
            },
            _ => PairedSample::FailedOrTimedOut,
        });
    }
    let report = PairedTimingReport::from_samples(&samples, 0, &plan).unwrap();
    // R41 case 10: a failed pair is slower than any bar and is never dropped.
    let with_a_failure = PairedTimingReport::from_samples(
        &[samples.as_slice(), &[PairedSample::FailedOrTimedOut]].concat(),
        0,
        &plan,
    )
    .unwrap();
    println!(
        "R41 estimator only (bar unknown: single Mac, loopback, {PAIRS} pairs, ms resolution): \
         {report:?}"
    );

    // Assert
    assert_eq!(report.pairs, PAIRS);
    assert_eq!(report.failed_or_timed_out, 0);
    assert!(report.p90.point <= report.p99.point);
    assert_eq!(with_a_failure.failed_or_timed_out, 1);
    assert_eq!(with_a_failure.p99.point, AddedTime::FailedOrTimedOut);
    gateway.close().await;
}
