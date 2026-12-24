//! Real process diagnostics during and after a loopback page and live follow.
use crate::{
    cli_process_scene::{CliProcessScene, PinnedKey},
    fake_router_sessions::message_item,
    gateway_socket_client::{ObservationEvents, item_of, tool_call},
    live_link_scene::{FORTY, QUIET, target},
};
use rustix::process::Signal;
use serde_json::json;
use std::collections::BTreeMap;

const CANARY: &str = "private-live-message-canary";

fn check_stats(line: &str, daemon: bool) {
    let fields: BTreeMap<_, _> = line
        .split_ascii_whitespace()
        .map(|field| field.split_once('=').unwrap())
        .collect();
    let counter = |name: &str| fields[name].parse::<u64>().unwrap();
    let limit = if daemon { 4_718_592 } else { 3_145_728 };
    assert_eq!(counter("limit_bytes"), limit);
    assert!((1..=limit).contains(&counter("peak_tracked_bytes")));
    assert!(counter("tracked_bytes") <= counter("peak_tracked_bytes"));
    assert_eq!(fields["within_budget"], "true");
    println!(
        "daemon={daemon} peak_tracked_bytes={} limit_bytes={limit}",
        counter("peak_tracked_bytes")
    );
    if daemon {
        assert_eq!(counter("control_reserve_bytes"), 262_144);
        assert!(counter("history_bytes_accepted") > 0);
        assert!(counter("live_bytes_accepted") > 0);
        assert!(counter("reads_admitted") >= 1);
    } else {
        assert!(counter("page_endings_read") >= 1);
    }
}

async fn newest_page(scene: &CliProcessScene, session: &str) {
    let args = json!({"target":target(session),"selector":{"kind":"newest"},
        "messageLimit":20, "maxBytes":512 * 1024});
    let (status, reply) = scene
        .bounded("page", tool_call(&scene.socket, "session_read_page", args))
        .await;
    assert!(status.is_success());
    let result = &reply["result"]["structuredContent"];
    assert_eq!(result["kind"], "ok");
    assert!(!result["page"]["messages"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_signal_keeps_both_processes_serving_and_shutdown_reports_again() {
    let directory = tempfile::Builder::new().prefix("").tempdir().unwrap();
    let mut scene = CliProcessScene::launch_in(PinnedKey::Daemons, |_| {}, directory).await;
    scene
        .gateway
        .line_starting("gateway-ready socket=", &scene.guard)
        .await;
    let config = scene
        .daemon
        .printed("daemon-quic-config ", &scene.guard)
        .await;
    for expected in [
        "profile=Narrow",
        "cc=bbr2_gcongestion",
        "conn_window=1048576",
        "stream_window=65536",
        "control_reserve=262144",
    ] {
        assert!(
            config
                .split_ascii_whitespace()
                .any(|field| field == expected)
        );
    }
    newest_page(&scene, FORTY).await;
    let mut events = scene
        .bounded(
            "open",
            ObservationEvents::open(&scene.socket, json!(target(FORTY))),
        )
        .await;
    loop {
        let event = scene.bounded("baseline", events.next()).await.unwrap();
        if event.name == "snapshotEnd" {
            break;
        }
        assert_eq!(event.name, "item");
    }
    scene
        .router
        .wait_for("open follow", |s| {
            s.open_follows.iter().any(|id| id == FORTY)
        })
        .await;
    scene.router.append(FORTY, message_item(41, CANARY));
    let event = scene.bounded("live item", events.next()).await.unwrap();
    assert_eq!(event.name, "item");
    assert_eq!(event.data["phase"], "live");
    assert_eq!(item_of(&event), json!(message_item(41, CANARY)));

    scene.daemon.signal(Signal::USR2);
    scene.gateway.signal(Signal::USR2);
    check_stats(
        &scene
            .daemon
            .line_starting("daemon-stats ", &scene.guard)
            .await,
        true,
    );
    check_stats(
        &scene
            .gateway
            .line_starting("gateway-stats ", &scene.guard)
            .await,
        false,
    );
    newest_page(&scene, QUIET).await;
    assert!(
        scene
            .router
            .snapshot()
            .calls_of("page")
            .iter()
            .any(|c| c.admitted && c.session_id.as_deref() == Some(QUIET))
    );
    drop(events);

    scene.gateway.signal(Signal::TERM);
    check_stats(
        &scene
            .gateway
            .line_starting("gateway-stats ", &scene.guard)
            .await,
        false,
    );
    assert!(scene.gateway.exit_status(&scene.guard).await.success());
    scene.daemon.signal(Signal::TERM);
    check_stats(
        &scene
            .daemon
            .line_starting("daemon-stats ", &scene.guard)
            .await,
        true,
    );
    assert!(scene.daemon.exit_status(&scene.guard).await.success());

    let ticket = scene
        .gateway_config
        .workspace_ticket
        .as_ref()
        .unwrap()
        .0
        .as_str();
    assert!(!ticket.is_empty());
    let leaks = scene
        .gateway
        .seen
        .iter()
        .chain(&scene.daemon.seen)
        .filter(|line| {
            line.contains(ticket) || line.contains(CANARY) || line.contains("SwitchboardTicket ")
        })
        .count();
    println!("TOTAL_LEAKS={leaks}");
    assert_eq!(leaks, 0);
}
