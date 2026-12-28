//! V2, R38, R40, R54 and gw/DEL-04's switch across the two shipped binaries as separate
//! processes: the screen's calls go in on the `agentstudio-gateway --remote-link` socket, cross
//! the real ML-DSA-65 tokio-quiche link to the `agentstudio-daemon` process, and reach the
//! fake Router here, which verifies every ticket the daemon hands it.
//!
//! What a case reads: the gateway's answers on its socket, the Router's own record of the
//! calls it got, Central's list's request count, and each process's stderr and exit status.
//! The daemon's internal counters live in another process and are not read.

use hyper::StatusCode;
use serde_json::{Value, json};

use crate::cli_process_scene::{CliProcessScene, PinnedKey};
use crate::fake_router_sessions::{item_bytes, message_item};
use crate::gateway_socket_client::{ObservationEvents, item_of, tool_call};
use crate::live_link_scene::{ELSEWHERE, FORTY, IN_MEMORY, QUIET, target};

fn target_json(name: &str) -> Value {
    serde_json::to_value(target(name)).unwrap()
}

/// The Router's items of `name`, as JSON.
fn router_items(scene: &CliProcessScene, name: &str) -> Vec<Value> {
    scene
        .router
        .items(name)
        .iter()
        .map(|item| serde_json::from_str(&item_bytes(item)).unwrap())
        .collect()
}

/// Every item of every message on a page, oldest first.
fn page_items(page: &Value) -> Vec<Value> {
    page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["items"].as_array().unwrap().clone())
        .collect()
}

/// One tool call on the gateway's socket; its structured answer.
async fn call(scene: &CliProcessScene, tool: &str, arguments: Value) -> Value {
    let (status, reply) = scene
        .bounded(tool, tool_call(&scene.socket, tool, arguments))
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["result"]["structuredContent"].clone()
}

async fn read_page(scene: &CliProcessScene, name: &str, selector: Value) -> Value {
    call(
        scene,
        "session_read_page",
        json!({
            "target": target_json(name),
            "selector": selector,
            "messageLimit": 20,
            "maxBytes": 512 * 1024,
        }),
    )
    .await
}

async fn inspect(scene: &CliProcessScene, name: &str) -> Value {
    call(
        scene,
        "provider_session_inspect",
        json!({ "target": target_json(name) }),
    )
    .await
}

async fn focus(scene: &CliProcessScene, name: &str, switch_number: u64) -> (bool, u64) {
    let (status, reply) = scene
        .bounded(
            "session_focus",
            tool_call(
                &scene.socket,
                "session_focus",
                json!({ "target": target_json(name), "switchNumber": switch_number }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let answer = &reply["result"]["structuredContent"];
    (
        answer["accepted"].as_bool().unwrap(),
        answer["currentSwitchNumber"].as_u64().unwrap(),
    )
}

/// The watch's history up to its cut: each item event's Router item.
async fn baseline(scene: &CliProcessScene, events: &mut ObservationEvents) -> Vec<Value> {
    let mut items = Vec::new();
    let mut turn_cut = None;
    loop {
        let event = scene
            .bounded("the next baseline event", events.next())
            .await
            .expect("the watch ended inside its baseline");
        match event.name.as_str() {
            "item" => {
                assert!(turn_cut.is_none(), "turn baseline must seal history");
                assert_eq!(event.data["phase"], "history");
                let payload = &event.data["record"]["event"];
                match payload["kind"].as_str() {
                    Some("sessionItem") => {
                        let item = item_of(&event);
                        assert!(item.is_object(), "{event:?}");
                        items.push(item);
                    }
                    Some("turnBaseline") => {
                        assert_eq!(payload, &json!({"kind":"turnBaseline","openTurnId":null}));
                        turn_cut = Some(event.data["cursor"].clone());
                    }
                    _ => panic!("unexpected history record {event:?}"),
                }
            }
            "snapshotEnd" => {
                assert_eq!(turn_cut.as_ref(), event.data.get("cursor"));
                assert!(turn_cut.is_some());
                return items;
            }
            other => panic!("not a baseline event: {other} {event:?}"),
        }
    }
}

async fn follow_open(scene: &CliProcessScene, name: &str) {
    scene
        .router
        .wait_for("the follow after the page", |seen| {
            seen.open_follows.iter().any(|open| open == name)
        })
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_r38_the_session_list_comes_from_central_and_the_router_reads_nothing() {
    // Arrange
    let scene = CliProcessScene::serving().await;

    // Act
    let (status, reply) = scene
        .bounded(
            "session_list",
            tool_call(
                &scene.socket,
                "session_list",
                json!({ "titleFilter": "parser" }),
            ),
        )
        .await;

    // Assert: Central answered with its filtered list; the Router got no call at all.
    assert_eq!(status, StatusCode::OK, "{reply}");
    let sessions = &reply["result"]["structuredContent"]["sessions"];
    assert_eq!(
        sessions,
        &json!([{
            "machineId": scene.central.machine_text(),
            "sessionId": FORTY,
            "title": "parser fix",
            "endpoint":target(FORTY).endpoint,
        }])
    );
    assert_eq!(scene.central_list.calls(), 1);
    assert_eq!(
        scene.central_list.queries(),
        vec!["title=parser".to_owned()]
    );
    assert!(scene.router.snapshot().calls.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_v2_pages_then_a_watch_and_its_live_turn_cross_the_link_between_processes() {
    // Arrange
    let scene = CliProcessScene::serving().await;
    let forty = router_items(&scene, FORTY);

    // Act: the newest page, the page older than it, then a watch and a live turn.
    let newest = read_page(&scene, FORTY, json!({ "kind": "newest" })).await;
    let older = read_page(
        &scene,
        FORTY,
        json!({
            "kind": "olderThan",
            "pinId": newest["page"]["pinId"],
            "before": newest["page"]["older"]["from"],
        }),
    )
    .await;
    let mut events = ObservationEvents::open(&scene.socket, target_json(FORTY)).await;
    let watched = baseline(&scene, &mut events).await;
    follow_open(&scene, FORTY).await;
    scene.router.push_text(FORTY, 41, "hel", "lo");
    scene.router.append(FORTY, message_item(41, "hello"));
    let mut live = Vec::new();
    for _ in 0..3 {
        live.push(scene.bounded("a live event", events.next()).await.unwrap());
    }

    // Assert: each page is the Router's items, unchanged, newest twenty then the twenty
    // before; the watch opens on its newest page (all forty fit the ordinary page limit),
    // then the turn's text, then its item.
    assert_eq!(newest["kind"], "ok", "{newest}");
    assert_eq!(page_items(&newest["page"]), forty[20..40].to_vec());
    assert_eq!(older["kind"], "ok", "{older}");
    assert_eq!(page_items(&older["page"]), forty[0..20].to_vec());
    assert_eq!(older["page"]["older"]["kind"], "exhausted");
    assert_eq!(watched, forty);
    let names: Vec<&str> = live.iter().map(|event| event.name.as_str()).collect();
    assert_eq!(names, ["livePiece", "livePiece", "item"], "{live:?}");
    assert_eq!(live[2].data["phase"], "live", "{:?}", live[2]);
    assert_eq!(
        item_of(&live[2]),
        serde_json::from_str::<Value>(&item_bytes(&message_item(41, "hello"))).unwrap()
    );
    // One gateway source read takes 64 items, so the screen's newest page brought all forty
    // across the link and its older page came from the gateway's copy of them; the watch's
    // newest page is the second Router read.
    let seen = scene.router.snapshot();
    let pages = seen.calls_of("page");
    assert_eq!(pages.len(), 2, "{pages:?}");
    assert!(
        pages[0].arguments.contains(r#""limit":64"#),
        "{}",
        pages[0].arguments
    );
    assert_eq!(seen.calls_of("follow").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_a1_inspect_crosses_the_link_and_tells_a_saved_session_from_a_running_one() {
    // Arrange
    let scene = CliProcessScene::serving().await;
    let newest = read_page(&scene, FORTY, json!({ "kind": "newest" })).await;

    // Act
    let saved = inspect(&scene, FORTY).await;
    let running = inspect(&scene, IN_MEMORY).await;
    let ungranted = inspect(&scene, ELSEWHERE).await;

    // Assert: each answer is the Router's readiness for that session, in the history the
    // pages read; a session in a workspace the ticket does not grant is refused before the
    // Router.
    assert_eq!(saved["target"], target_json(FORTY), "{saved}");
    assert_eq!(saved["history"], "available");
    assert_eq!(
        saved["readiness"],
        json!({
            "kind": "savedNotLoaded",
            "historyId": newest["page"]["asOf"]["historyId"],
            "savedHead": "40",
        })
    );
    assert_eq!(running["readiness"]["kind"], "live", "{running}");
    assert_eq!(running["readiness"]["savedHead"], "5");
    assert!(running["readiness"]["routerRunId"].is_string(), "{running}");
    assert_eq!(ungranted["mcpResult"], "error", "{ungranted}");
    assert_eq!(ungranted["kind"], "notFound", "{ungranted}");
    let inspected: Vec<Option<String>> = scene
        .router
        .snapshot()
        .calls_of("inspect")
        .iter()
        .map(|call| call.session_id.clone())
        .collect();
    assert_eq!(
        inspected,
        [Some(FORTY.to_owned()), Some(IN_MEMORY.to_owned())]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_a1_search_crosses_the_link_and_a_hit_opens_around_it() {
    // Arrange
    let mut scene = CliProcessScene::serving().await;

    // Act: search the endpoint, then read the page around the first hit.
    let found = call(
        &scene,
        "session_search",
        json!({
            "scope": { "kind": "workspace", "endpoint": target_json(FORTY)["endpoint"] },
            "words": "message 3",
            "limit": 50,
        }),
    )
    .await;
    let hits = found["hits"].as_array().expect("search hits").clone();
    let around = read_page(
        &scene,
        FORTY,
        json!({ "kind": "around", "hit": hits[0]["hit"] }),
    )
    .await;

    // Assert: the Router's hits in the sessions the ticket grants, each on its own session's
    // gateway target, with no depth or cut the Router never measured; the page around a hit
    // holds the hit's item, unchanged since the search.
    assert_eq!(found["kind"], "ok", "{found}");
    assert_eq!(found["truncated"], false);
    let mut expected: Vec<(Value, String)> = std::iter::once(3)
        .chain(30..=39)
        .map(|place| (target_json(FORTY), format!("item-{place:04}")))
        .collect();
    expected.push((target_json(QUIET), "item-0003".to_owned()));
    expected.push((target_json(IN_MEMORY), "item-0003".to_owned()));
    let found_hits: Vec<(Value, String)> = hits
        .iter()
        .map(|hit| {
            assert!(
                hit.get("depthAtCut").is_none() && hit.get("cut").is_none(),
                "{hit}"
            );
            (
                hit["target"].clone(),
                hit["hit"]["itemId"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(found_hits, expected);
    assert_eq!(around["kind"], "ok", "{around}");
    assert_eq!(around["page"]["hit"], "unchanged");
    let three = serde_json::from_str::<Value>(&item_bytes(&message_item(3, "message 3"))).unwrap();
    assert!(page_items(&around["page"]).contains(&three), "{around}");
    let seen = scene.router.snapshot();
    assert_eq!(seen.calls_of("search").len(), 1);
    assert!(seen.calls_of("search")[0].admitted);
    scene.gateway.signal(rustix::process::Signal::TERM);
    assert!(scene.gateway.exit_status(&scene.guard).await.success());
    assert!(
        scene
            .gateway
            .seen
            .iter()
            .any(|line| line.contains("word_bytes=9"))
    );
    assert!(
        scene
            .gateway
            .seen
            .iter()
            .all(|line| !line.contains("message 3"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_del04_the_screens_switches_cross_the_processes_and_a_late_one_is_refused() {
    // Arrange
    let scene = CliProcessScene::serving().await;

    // Act: on the forty-message tab, switch to the quiet one, then a late switch back
    // arrives and the screen still reads the other tab.
    let first = focus(&scene, FORTY, 1).await;
    let forty = page_items(&read_page(&scene, FORTY, json!({ "kind": "newest" })).await["page"]);
    let second = focus(&scene, QUIET, 2).await;
    let quiet = page_items(&read_page(&scene, QUIET, json!({ "kind": "newest" })).await["page"]);
    let late = focus(&scene, FORTY, 1).await;
    let background =
        page_items(&read_page(&scene, FORTY, json!({ "kind": "newest" })).await["page"]);

    // Assert
    assert_eq!(first, (true, 1));
    assert_eq!(forty.len(), 20);
    assert_eq!(second, (true, 2));
    assert_eq!(quiet, router_items(&scene, QUIET));
    assert_eq!(late, (false, 2), "a late switch is answered, not taken");
    assert_eq!(background, forty, "the other tab is still read");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_r54_a_revocation_the_daemon_reloads_ends_the_watch_not_admitted() {
    // Arrange: watching, with one live item already shown.
    let mut scene = CliProcessScene::serving().await;
    let mut events = ObservationEvents::open(&scene.socket, target_json(FORTY)).await;
    baseline(&scene, &mut events).await;
    follow_open(&scene, FORTY).await;
    scene.router.append(FORTY, message_item(41, "before"));
    let shown = scene.bounded("the live item", events.next()).await.unwrap();
    let pages_before = scene.router.snapshot().calls_of("page").len();

    // Act: Central's revocation reaches the daemon through its config and SIGHUP.
    scene.revoke_workspace().await;
    let ending = scene.bounded("the watch's ending", events.next()).await;
    let next_read = read_page(&scene, FORTY, json!({ "kind": "newest" })).await;

    // Assert: the watch ends not admitted, the next read is refused before the Router, and
    // the daemon let go of the Router's follow.
    assert_eq!(shown.name, "item");
    let ending = ending.expect("the watch ended without an ending");
    assert_eq!(ending.name, "ended", "{ending:?}");
    assert_eq!(ending.data["reason"], "notAdmitted", "{ending:?}");
    assert_eq!(next_read["mcpResult"], "error", "{next_read}");
    assert_eq!(next_read["kind"], "notFound", "{next_read}");
    scene
        .router
        .wait_for("the follow's connection go", |seen| {
            seen.follows_dropped == 1 && seen.open_follows.is_empty()
        })
        .await;
    assert_eq!(scene.router.snapshot().calls_of("page").len(), pages_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_a_sighup_presents_the_refreshed_ticket_on_the_live_connection() {
    // Arrange
    let mut scene = CliProcessScene::serving().await;
    let first_grant = scene.gateway.seen.iter().find_map(|line| {
        line.strip_prefix("gateway-link ticket-accepted grant_generation=")
            .map(str::to_owned)
    });

    // Act
    scene.refresh_gateway_ticket(1).await;
    let refreshed_grant = scene
        .gateway
        .line_starting(
            "gateway-link ticket-accepted grant_generation=",
            &scene.guard,
        )
        .await;
    let page = read_page(&scene, FORTY, json!({ "kind": "newest" })).await;

    // Assert: the daemon accepted the new ticket as a new grant on the same connection,
    // and reads go on.
    assert!(first_grant.is_some(), "{:?}", scene.gateway.seen);
    assert_ne!(Some(refreshed_grant), first_grant);
    assert!(
        !scene
            .gateway
            .seen
            .iter()
            .any(|line| line.contains("connection-lost"))
    );
    assert_eq!(page["kind"], "ok", "{page}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_r40_a_gateway_pinned_to_another_key_serves_nothing_and_the_router_reads_nothing() {
    // Arrange: Central's record for the daemon's address carries a key the daemon does not
    // hold.
    let mut scene = CliProcessScene::launch(PinnedKey::Another).await;

    // Act
    let refused = scene
        .gateway
        .line_starting("gateway-link-refused ", &scene.guard)
        .await;
    let status = scene.gateway.exit_status(&scene.guard).await;

    // Assert: the gateway ends with an error before it binds a socket; nothing reached the
    // Router.
    assert!(!status.success(), "{status:?}");
    assert!(refused.starts_with("stage=dial"), "{refused}");
    assert!(
        !scene
            .gateway
            .seen
            .iter()
            .any(|line| line.starts_with("gateway-ready")),
        "{:?}",
        scene.gateway.seen
    );
    assert!(!scene.socket.exists());
    assert!(scene.router.snapshot().calls.is_empty());
}

#[cfg(all(feature = "staged-authority", not(feature = "staged-bearer-file")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfigured_person_feed_listens_but_rejects_a_real_gateway_ticket() {
    use crate::central_ticket_fixture::{Central, UTC_START_MS, workspace};
    use crate::fixture_isolation::isolated_config;
    use crate::signed_process::{RunningProcess, fresh_gateway_program, peer_config, write_json};
    use agentstudio_gateway::remote::remote_cli_config::{
        RemoteEndpointConfig, RemoteLinkConfig, WorkspaceTicketText,
    };
    use agentstudio_link_quiche::TokioLinkClock;
    use rustix::process::Signal;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let central = Central::new();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let input = json!({
        "router":"127.0.0.1:0","bind":"127.0.0.1:0",
        "organization_id":central.organization.to_string(),"machine_id":central.machine_text(),
        "serving_generation":1,"utc_origin_unix_ms":UTC_START_MS,
        "peer_public_key_out":dir.canonicalize().unwrap().join("daemon-peer.pub.json"),
        "central_person_authority_link":{
            "url":format!("wss://127.0.0.1:1/v1/organizations/{}/ws/cli",central.organization),
            "person_id":central.persons[0].to_string()
        }
    });
    isolated_config(&serde_json::from_value(input.clone()).unwrap());
    let daemon_path = dir.join("daemon.json");
    write_json(&daemon_path, &input);
    let guard = TokioLinkClock::starting_now(UTC_START_MS);
    let mut daemon = RunningProcess::spawn_with_env(
        "agentstudio-daemon",
        Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon")),
        &["--config", daemon_path.to_str().unwrap()],
        &[("NO_PROXY", "*")],
    );
    let address = daemon
        .line_starting("daemon-ready addr=", &guard)
        .await
        .parse()
        .unwrap();
    assert_eq!(
        daemon.printed("daemon-build staged=", &guard).await,
        "staged-authority"
    );
    daemon
        .printed(
            "daemon-central-credential reason=waiting-for-fresh-credential",
            &guard,
        )
        .await;
    let endpoint = target(FORTY).endpoint;
    let path = dir.join("gateway.json");
    let ticket = central.ticket(&[workspace(0)], UTC_START_MS);
    let config = RemoteLinkConfig {
        extra_endpoints: vec![],
        session_endpoints: Default::default(),
        peer_auth: None,
        staged_peer_policy: None,
        socket: dir.join("gw.sock"),
        endpoint: RemoteEndpointConfig {
            service_id: endpoint.service_id,
            endpoint_id: endpoint.endpoint_id,
        },
        machine_id: uuid::Uuid::from_bytes(*central.machine.as_bytes()),
        router_broker: None,
        peer: Some(peer_config(&central.record(
            &crate::signed_process::diagnostic_key(dir, address, 1, &central),
            1,
            address,
        ))),
        workspace_ticket: Some(WorkspaceTicketText(
            String::from_utf8(ticket.as_bytes().to_vec()).unwrap(),
        )),
        central_person_link: None,
        central_session_list: None,
        sessions: std::collections::BTreeMap::from([(FORTY.to_string(), 1)]),
        utc_origin_unix_ms: Some(UTC_START_MS),
    };
    write_json(&path, &config);
    let mut gateway = RunningProcess::spawn(
        "agentstudio-gateway",
        &fresh_gateway_program(),
        &["--remote-link", path.to_str().unwrap()],
    );
    let refusal = gateway
        .line_starting("gateway-link-refused stage=ticket", &guard)
        .await;
    assert!(refusal.contains("AuthorityUnavailable"));
    assert!(!gateway.exit_status(&guard).await.success());
    assert!(!config.socket.exists());
    daemon.signal(Signal::TERM);
    assert!(daemon.exit_status(&guard).await.success());
    assert!(
        !daemon
            .seen
            .iter()
            .any(|line| line.contains("authority-ready"))
    );
}

#[path = "parallel_observers.rs"]
mod parallel_observers;
