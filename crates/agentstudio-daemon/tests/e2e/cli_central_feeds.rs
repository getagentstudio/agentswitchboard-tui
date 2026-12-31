//! gw/DEL-02 and gw/DEL-04 on Central's live feeds (`sessions/DEL-22`, `sessions/DEL-23`,
//! R40): the two shipped binaries as separate signed processes, the daemon's authority read
//! from Central's Machine-Link and the gateway's ticket and session list from Central's
//! Person-Link, both over real `central-link-protocol` WebSocket frames.
//!
//! What a case reads: the gateway's answers on its socket, Central's record of the upgrades,
//! sync sessions, calls and tickets it issued, the Router's record of the calls it got, and
//! each process's stdout, stderr and exit status.

use central_link_protocol::ticket_authority_feed::{AuthorityDelta, AuthorityFloor};
use rustix::process::Signal;
use serde_json::{Value, json};

use crate::central_feeds_scene::CentralFeedsScene;
use crate::central_link_fixture::{
    MACHINE_TOKEN, MACHINE_TOKEN_V2, PERSON_BEARER, PERSON_BEARER_V2,
};
use crate::central_ticket_fixture::workspace;
use crate::fake_router_sessions::message_item;
use crate::gateway_socket_client::ObservationEvents;
use crate::live_link_scene::{FORTY, QUIET, target};

fn target_json(name: &str) -> Value {
    serde_json::to_value(target(name)).unwrap()
}

async fn read_newest(scene: &CentralFeedsScene, name: &str) -> Value {
    scene
        .call(
            "session_read_page",
            json!({
                "target": target_json(name),
                "selector": { "kind": "newest" },
                "messageLimit": 20,
                "maxBytes": 512 * 1024,
            }),
        )
        .await
}

/// Picker metadata the gateway derives for every row Central's fixture lists:
/// `central_link_fixture` sends `sessionState: "active"` and
/// `registeredAt: "2026-12-10T00:00:00.000Z"`, and the gateway reaches each
/// listed machine through a static remote peer.
const LISTED_SESSION_STATE: &str = "active";
const LISTED_REGISTERED_AT_MS: u64 = 1_796_860_800_000;

/// One `session_list` row for a session Central lists for the remote Mac.
fn listed_row(scene: &CentralFeedsScene, session_id: &str, title: &str) -> Value {
    json!({
        "machineId": scene.central.machine_text(),
        "endpoint": target(FORTY).endpoint,
        "workspaceId": workspace(0).to_string(),
        "sessionId": session_id,
        "title": title,
        "sessionState": LISTED_SESSION_STATE,
        "registeredAtMs": LISTED_REGISTERED_AT_MS,
    })
}

/// The watch's history up to its cut.
async fn baseline(scene: &CentralFeedsScene, events: &mut ObservationEvents) {
    loop {
        let event = scene
            .bounded("the next baseline event", events.next())
            .await
            .expect("the watch ended inside its baseline");
        if event.name == "snapshotEnd" {
            return;
        }
    }
}

/// Ends both processes and reads every line each printed.
async fn every_line_printed(scene: &mut CentralFeedsScene) -> Vec<String> {
    let guard = scene.guard;
    scene.gateway().signal(Signal::TERM);
    assert!(scene.gateway().exit_status(&guard).await.success());
    scene.daemon.signal(Signal::TERM);
    assert!(scene.daemon.exit_status(&guard).await.success());
    let mut lines = scene.daemon.seen.clone();
    lines.extend(scene.gateway().seen.iter().cloned());
    lines
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_central_live_feeds_bootstrap_cut_a_pushed_revocation_refresh_and_leak_nothing() {
    // Arrange + Act 1, bootstrap: the daemon's feed is whole before the gateway starts; the
    // gateway asks Central for its ticket, dials, and lists sessions.
    live_revocation(CentralFeedsScene::serving().await).await;
}

// The ordinary tool client omits the directory header, so request the same
// extended session list as the native picker on the real gateway socket.
async fn assert_workspace_name(scene: &CentralFeedsScene) {
    use http_body_util::{BodyExt, Full};
    let stream = tokio::net::UnixStream::connect(&scene.socket)
        .await
        .unwrap();
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .unwrap();
    let body = json!({"jsonrpc":"2.0","id":"directory","method":"tools/call",
        "params":{"name":"session_list","arguments":{}}});
    let request = hyper::Request::post("/mcp")
        .header("Host", "gateway")
        .header("AgentStudio-Wire-Version", "1")
        .header(
            agentstudio_gateway_contract::session_list_wire::DIRECTORY_HEADER,
            "1",
        )
        .body(Full::new(bytes::Bytes::from(body.to_string())))
        .unwrap();
    let read = async move {
        let response = sender.send_request(request).await.unwrap();
        assert_eq!(response.status(), hyper::StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let (reply, closed) = tokio::join!(read, connection);
    closed.unwrap();
    let rows = &reply["result"]["structuredContent"]["workspaces"];
    assert_eq!(rows[0]["workspaceId"], workspace(0).to_string());
    assert_eq!(rows[0]["name"], "Switchboard");
}

async fn live_revocation(mut scene: CentralFeedsScene) {
    scene
        .bounded("workspace directory", assert_workspace_name(&scene))
        .await;
    let listed = scene
        .call("session_list", json!({ "titleFilter": "parser" }))
        .await;
    let inspected = scene
        .call(
            "provider_session_inspect",
            json!({ "target": target_json(FORTY) }),
        )
        .await;
    let first_page = read_newest(&scene, FORTY).await;
    let quiet_page = read_newest(&scene, QUIET).await;

    // Act 2, a pushed revocation: Central raises person 0's membership epoch in workspace 0
    // on the authority feed while a watch is open, with one live item already shown (as
    // `cli_r54`). No signal reaches the daemon.
    let mut events = ObservationEvents::open(&scene.socket, target_json(FORTY)).await;
    baseline(&scene, &mut events).await;
    scene
        .router
        .wait_for("the follow after the page", |seen| {
            seen.open_follows.iter().any(|open| open == FORTY)
        })
        .await;
    scene.router.append(FORTY, message_item(41, "before"));
    let shown = scene.bounded("the live item", events.next()).await;
    let person = scene.central.persons[0];
    scene.feeds.push(AuthorityDelta::Floor {
        floor: AuthorityFloor::Membership {
            person_id: person.to_string().parse().unwrap(),
            workspace_id: workspace(0).to_string().parse().unwrap(),
            workspace_auth_epoch: 2,
            reads_sessions: true,
        },
    });
    let ending = scene.bounded("the watch's ending", events.next()).await;
    let cut_page = read_newest(&scene, FORTY).await;
    let pages_while_cut = scene.router.snapshot().calls_of("page").len();

    // Act 3, a refresh: Central now issues tickets at the new epoch; SIGHUP makes the gateway
    // ask for one over the Person-Link and present it on the live connection.
    scene.feeds.issue_at_epoch(2);
    let guard = scene.guard;
    scene.gateway().signal(Signal::HUP);
    scene
        .gateway()
        .line_starting("gateway-ticket-refresh-sent", &guard)
        .await;
    scene
        .gateway()
        .line_starting("gateway-link ticket-accepted grant_generation=", &guard)
        .await;
    scene
        .router
        .append(FORTY, message_item(42, "after the refresh"));
    let refreshed_page = read_newest(&scene, FORTY).await;

    // Act 4: end both processes and read everything they printed.
    let lines = every_line_printed(&mut scene).await;

    // Assert 1: Central's own list, filtered; the Router read nothing for it; the far Mac's
    // session read across the link under Central's ticket.
    assert_eq!(
        listed["sessions"],
        json!([listed_row(&scene, FORTY, "parser fix")]),
        "{listed}"
    );
    assert_eq!(
        inspected["readiness"]["kind"], "savedNotLoaded",
        "{inspected}"
    );
    assert_eq!(first_page["kind"], "ok", "{first_page}");
    assert_eq!(quiet_page["kind"], "ok", "{quiet_page}");
    // Assert 2: the push alone cut the watch and the next read, before the Router.
    assert_eq!(shown.map(|event| event.name).as_deref(), Some("item"));
    let ending = ending.expect("the watch ended without an ending");
    assert_eq!(ending.name, "ended", "{ending:?}");
    assert_eq!(ending.data["reason"], "notAdmitted", "{ending:?}");
    assert_eq!(cut_page["mcpResult"], "error", "{cut_page}");
    assert_eq!(cut_page["kind"], "notFound", "{cut_page}");
    // Assert 3: the refreshed ticket reads again, and reached the Router as a new read.
    assert_eq!(refreshed_page["kind"], "ok", "{refreshed_page}");
    assert!(scene.router.snapshot().calls_of("page").len() > pages_while_cut);
    let record = scene.feeds.record.lock().unwrap();
    assert_eq!(record.refused_upgrades, 0);
    assert_eq!(
        record.sync_ids.len(),
        1,
        "one feed session, never re-subscribed"
    );
    assert_eq!(
        record.ticket_calls, 2,
        "the bootstrap ticket and the refresh"
    );
    assert!(record.list_calls >= 2, "startup and the screen's list");
    // Assert 4: no SIGHUP reached the daemon, and no secret reached any output.
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("daemon-central-authority-ready"))
    );
    assert!(!lines.iter().any(|line| line.starts_with("daemon-reloaded")));
    let mut secrets = vec![MACHINE_TOKEN.to_owned(), PERSON_BEARER.to_owned()];
    secrets.extend(record.issued_tokens.iter().cloned());
    #[cfg(feature = "staged-bearer-file")]
    if !record.authority.attempts.is_empty() {
        assert_eq!(record.authority.attempts, [0]);
        assert_eq!(record.authority.machine, 0);
        assert_eq!(record.authority.replays, 0);
        secrets.extend(crate::central_link_fixture::person_feed_fixture::TOKENS.map(String::from));
    }
    let leaks = lines
        .iter()
        .filter(|line| secrets.iter().any(|secret| line.contains(secret.as_str())))
        .count();
    println!(
        "TOTAL_LEAKS={leaks} lines={} secrets={}",
        lines.len(),
        secrets.len()
    );
    assert_eq!(leaks, 0, "{lines:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_central_a_daemon_whose_feed_is_not_whole_admits_nothing_and_the_gateway_serves_nothing()
 {
    // Arrange: Central sends the snapshot but holds back Ready.
    let mut scene = CentralFeedsScene::with_daemon(true).await;

    // Act: the gateway gets Central's ticket and presents it to the fenced daemon.
    let guard = scene.guard;
    let refused = scene
        .launch_gateway()
        .line_starting("gateway-link-refused ", &guard)
        .await;
    let status = scene.gateway().exit_status(&guard).await;
    scene.feeds.release_ready();
    let ready = scene
        .daemon
        .line_starting("daemon-central-authority-ready", &guard)
        .await;

    // Assert: the daemon refused the ticket as authority-unavailable; the gateway ended
    // before it bound a socket; nothing reached the Router; the feed became whole only
    // when Central said Ready.
    assert!(refused.starts_with("stage=ticket"), "{refused}");
    assert!(refused.contains("AuthorityUnavailable"), "{refused}");
    assert!(!status.success(), "{status:?}");
    assert!(!scene.socket.exists());
    assert!(scene.router.snapshot().calls.is_empty());
    assert!(ready.starts_with(" sync="), "{ready}");
    assert_eq!(scene.feeds.record.lock().unwrap().ticket_calls, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_central_sighup_reloads_rotated_machine_and_person_tokens_and_refuses_target_change() {
    let mut scene = CentralFeedsScene::serving().await;
    let guard = scene.guard;
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    let pages = scene.router.snapshot().calls_of("page").len();
    assert!(pages > 0);

    // Central closes the feed, then rejects the daemon's stale upgrade.
    scene.feeds.rotate_credentials();
    scene
        .daemon
        .line_starting("daemon-central-authority-lost reason=closed", &guard)
        .await;
    let refused = read_newest(&scene, FORTY).await;
    assert_eq!(refused["kind"], "notFound");
    assert_eq!(scene.router.snapshot().calls_of("page").len(), pages);
    scene
        .daemon
        .line_starting(
            "daemon-central-authority-lost reason=upgrade-refused-401",
            &guard,
        )
        .await;

    scene.reload_daemon(|config| {
        let link = config.central_authority_link.as_mut().unwrap();
        link.machine_token.0 = MACHINE_TOKEN_V2.into();
    });
    scene
        .daemon
        .line_starting("daemon-reloaded central-link-and-sessions", &guard)
        .await;
    scene
        .daemon
        .line_starting("daemon-central-authority-ready sync=", &guard)
        .await;

    scene.reload_gateway(|link| link.bearer_token.as_mut().unwrap().0 = PERSON_BEARER_V2.into());
    for prefix in [
        "gateway-central-bearer-reloaded",
        "gateway-ticket-refresh-sent",
        "gateway-link ticket-accepted grant_generation=",
    ] {
        scene.gateway().line_starting(prefix, &guard).await;
    }
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    assert!(scene.router.snapshot().calls_of("page").len() > pages);
    let listed = scene
        .call("session_list", json!({"titleFilter": "parser"}))
        .await;
    assert_eq!(
        listed["sessions"],
        json!([listed_row(&scene, FORTY, "parser fix")])
    );

    // Check each target independently. A rejected file must not replace the directory.
    let machine = crate::cli_process_scene::uuid_of(*scene.central.machine.as_bytes());
    scene.reload_daemon(|config| {
        config.machine_id =
            uuid::Uuid::from_bytes(crate::central_ticket_fixture::v7_bytes(0x41, 1));
        config.sessions.clear();
    });
    scene
        .daemon
        .line_starting(
            "daemon-reload-refused reason=the central link target changed",
            &guard,
        )
        .await;
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    scene.reload_daemon(|config| {
        config.machine_id = machine;
        let link = config.central_authority_link.as_mut().unwrap();
        link.url = link.url.replace("ws://", "wss://");
        link.machine_token.0 = MACHINE_TOKEN.into();
    });
    scene
        .daemon
        .line_starting(
            "daemon-reload-refused reason=the central link target changed",
            &guard,
        )
        .await;
    scene.reload_gateway(|link| {
        link.url = link.url.replace("ws://", "wss://");
        link.bearer_token.as_mut().unwrap().0 = PERSON_BEARER.into();
    });
    scene
        .gateway()
        .line_starting(
            "gateway-ticket-refresh-refused reason=the central link target changed",
            &guard,
        )
        .await;
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    let after = scene
        .call("session_list", json!({"titleFilter": "parser"}))
        .await;
    assert_eq!(after["sessions"], listed["sessions"]);

    let lines = every_line_printed(&mut scene).await;
    let record = scene.feeds.record.lock().unwrap();
    assert!(record.refused_upgrades > 0);
    assert_eq!(record.sync_ids.len(), 2);
    assert_eq!(record.person_upgrades, 2);
    assert_eq!(record.ticket_calls, 2);
    assert_eq!(record.issued_tokens.len(), 2);
    assert!(record.list_calls >= 3);
    let secrets = [
        MACHINE_TOKEN,
        MACHINE_TOKEN_V2,
        PERSON_BEARER,
        PERSON_BEARER_V2,
    ];
    let leaks = lines
        .iter()
        .filter(|line| {
            secrets
                .iter()
                .copied()
                .chain(record.issued_tokens.iter().map(String::as_str))
                .any(|secret| line.contains(secret))
        })
        .count();
    println!("TOTAL_LEAKS={leaks} lines={}", lines.len());
    assert_eq!(leaks, 0);
}

fn register_binding(
    log: &rusqlite::Connection,
    session: &crate::fake_router_sessions::FakeSession,
) {
    let id = &session.session_id;
    log.execute(
        "INSERT INTO session_headers (session_log_id, session_key, workspace_id, agent_session_id,
         current_history_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 1, 1)",
        rusqlite::params![
            session.history_id.to_string(),
            format!("mac/fixture/{id}"),
            session.workspace.map(|workspace| workspace.to_string()),
            id,
            session.history_id.to_string(),
        ],
    )
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_central_session_log_discovers_new_sessions_and_multi_page_list_without_sighup() {
    use crate::fake_router_sessions::{FakeSession, SessionKeeping};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session-log.sqlite");
    let log = rusqlite::Connection::open(&path).unwrap();
    log.execute_batch(
        "PRAGMA journal_mode = WAL;
        CREATE TABLE session_headers (
            session_log_id TEXT PRIMARY KEY NOT NULL,
            session_key TEXT NOT NULL UNIQUE,
            central_session_id TEXT,
            workspace_id TEXT,
            agent_kind TEXT,
            agent_session_id TEXT,
            current_history_id TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );",
    )
    .unwrap();
    let initial = FakeSession::new("s-initial", 1, Some(workspace(0)), SessionKeeping::Saved, 1);
    let local = FakeSession::new("s-local", 2, None, SessionKeeping::Saved, 1);
    register_binding(&log, &initial);
    register_binding(&log, &local);
    // The fake HTTP server fixes its addresses at bind. Reserve an empty history and
    // publish its first event only after the two processes are serving.
    let dynamic = FakeSession::new("s-dynamic", 3, Some(workspace(0)), SessionKeeping::Saved, 0);
    let mut scene = CentralFeedsScene::with_session_log(
        path.clone(),
        vec![initial.clone(), local.clone(), dynamic.clone()],
    )
    .await;
    {
        // A stale Central listing must never override a local-only Router binding.
        let mut record = scene.feeds.record.lock().unwrap();
        let mut stale = local;
        stale.workspace = Some(workspace(0));
        record.sessions = vec![initial, stale];
        record.page_size = Some(1);
    }
    scene.start_gateway().await;
    let guard = scene.guard;
    let listed = scene.call("session_list", json!({})).await;
    assert_eq!(
        listed["sessions"],
        json!([
            listed_row(&scene, "s-initial", "s-initial"),
            listed_row(&scene, "s-local", "s-local")
        ])
    );
    assert_eq!(scene.feeds.record.lock().unwrap().list_calls, 4);
    assert_eq!(read_newest(&scene, "s-initial").await["kind"], "ok");
    let calls = scene.router.snapshot().calls.len();
    assert!(calls > 0);
    let denied = read_newest(&scene, "s-local").await;
    assert_eq!(denied["kind"], "notFound", "{denied}");
    assert_eq!(scene.router.snapshot().calls.len(), calls);

    // No signal or restart. Central learns the new address and the Router commits the binding.
    let item = message_item(1, "created after startup");
    scene.router.append("s-dynamic", item.clone());
    register_binding(&log, &dynamic);
    scene.feeds.record.lock().unwrap().sessions.push(dynamic);
    let updated = scene.call("session_list", json!({})).await;
    assert_eq!(
        updated["sessions"],
        json!([
            listed_row(&scene, "s-initial", "s-initial"),
            listed_row(&scene, "s-local", "s-local"),
            listed_row(&scene, "s-dynamic", "s-dynamic")
        ])
    );
    assert_eq!(scene.feeds.record.lock().unwrap().list_calls, 7);
    let live = read_newest(&scene, "s-dynamic").await;
    assert_eq!(live["kind"], "ok", "{live}");
    assert_eq!(live["page"]["messages"][0]["items"][0], json!(item));

    scene.reload_daemon(|config| config.session_log_path = Some(path.with_extension("other")));
    assert_eq!(
        scene
            .daemon
            .line_starting("daemon-reload-refused reason=", &guard)
            .await,
        "the session log path changed"
    );
    assert_eq!(read_newest(&scene, "s-dynamic").await["kind"], "ok");
    assert_eq!(
        scene
            .router
            .snapshot()
            .calls_of("page")
            .iter()
            .filter(|call| { call.session_id.as_deref() == Some("s-dynamic") && call.admitted })
            .count(),
        2
    );

    scene.gateway().signal(Signal::TERM);
    assert!(scene.gateway().exit_status(&guard).await.success());
    scene.daemon.signal(Signal::TERM);
    assert!(scene.daemon.exit_status(&guard).await.success());
    let gateway = scene.gateway.as_ref().unwrap();
    let record = scene.feeds.record.lock().unwrap();
    assert_eq!(record.issued_tokens.len(), 1);
    assert_eq!(record.sync_ids.len(), 1);
    let leaks = scene
        .daemon
        .seen
        .iter()
        .chain(&gateway.seen)
        .filter(|line| {
            [MACHINE_TOKEN, PERSON_BEARER]
                .into_iter()
                .chain(record.issued_tokens.iter().map(String::as_str))
                .any(|secret| line.contains(secret))
        })
        .count();
    println!(
        "TOTAL_LEAKS={leaks} lines={}",
        scene.daemon.seen.len() + gateway.seen.len()
    );
    assert_eq!(leaks, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_serves_new_reads_during_a_bearer_reload_behind_a_held_list() {
    let mut scene = CentralFeedsScene::serving().await;
    let guard = scene.guard;
    let (entered, release) = scene.feeds.hold_next_list();
    let socket = scene.socket.clone();
    let listing = tokio::spawn(async move {
        crate::gateway_socket_client::tool_call(&socket, "session_list", json!({})).await
    });
    scene
        .bounded("Central received the list", entered)
        .await
        .unwrap();

    // Wait for the signal handler itself before connecting a new Unix client.
    scene.gateway().signal(Signal::HUP);
    scene
        .gateway()
        .line_starting("gateway-central-bearer-reload-queued", &guard)
        .await;
    let page = read_newest(&scene, FORTY).await;
    assert_eq!(page["kind"], "ok");
    assert!(!listing.is_finished());
    assert_eq!(scene.feeds.record.lock().unwrap().ticket_calls, 1);

    release.send(()).unwrap();
    let (_, reply) = scene.bounded("held list", listing).await.unwrap();
    assert!(reply["result"]["structuredContent"]["sessions"].is_array());
    scene
        .gateway()
        .line_starting("gateway-link ticket-accepted grant_generation=", &guard)
        .await;
    assert_eq!(scene.feeds.record.lock().unwrap().ticket_calls, 2);
    every_line_printed(&mut scene).await;
}

#[cfg(feature = "staged-bearer-file")]
#[path = "person_authority_cases.rs"]
mod person_authority_cases;
