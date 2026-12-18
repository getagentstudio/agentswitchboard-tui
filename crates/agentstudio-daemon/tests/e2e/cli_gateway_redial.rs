//! Keep one remote gateway alive across a real daemon exit. Central serves both WebSocket
//! routes locally. Each daemon has its own Router and its own record of admitted reads.

use std::os::unix::fs::MetadataExt;

use agentstudio_gateway::remote::remote_cli_config::{RemoteLinkConfig, WorkspaceTicketText};
use rustix::process::Signal;
use serde_json::json;

use crate::central_feeds_scene::CentralFeedsScene;
use crate::central_link_fixture::{MACHINE_TOKEN, PERSON_BEARER, PERSON_BEARER_V2};
use crate::live_link_scene::{FORTY, target};

const OTHER_TICKET: &str = "redial-fixture-other-ticket";

async fn assert_fresh_page(scene: &CentralFeedsScene, socket_inode: u64) {
    assert_eq!(
        std::fs::metadata(&scene.socket).unwrap().ino(),
        socket_inode
    );
    let before = scene.router.snapshot().calls.len();
    let page = scene
        .call(
            "session_read_page",
            json!({
                "target": target(FORTY),
                "selector": { "kind": "newest" },
                "messageLimit": 20,
                "maxBytes": 512 * 1024,
            }),
        )
        .await;
    assert_eq!(page["kind"], "ok");
    assert!(
        scene
            .router
            .snapshot()
            .calls
            .iter()
            .skip(before)
            .any(|call| call.tool == "page"
                && call.session_id.as_deref() == Some(FORTY)
                && call.admitted),
        "the active daemon's Router did not admit a new page"
    );
}

async fn stop_first_daemon(scene: &mut CentralFeedsScene) -> Vec<String> {
    let guard = scene.guard;
    scene.daemon.signal(Signal::TERM);
    assert!(scene.daemon.exit_status(&guard).await.success());
    scene
        .gateway()
        .line_starting("gateway-link connection-lost", &guard)
        .await;
    std::mem::take(&mut scene.daemon.seen)
}

async fn expect_recovery(scene: &mut CentralFeedsScene) {
    let guard = scene.guard;
    // Consume only new lines. The bootstrap ticket was accepted before gateway-ready.
    scene
        .gateway()
        .line_starting("gateway-link ticket-accepted grant_generation=", &guard)
        .await;
    let number = scene
        .gateway()
        .line_starting("gateway-link reconnected connection=", &guard)
        .await;
    assert!(number.parse::<u64>().unwrap() > 1);
    let record = scene.feeds.record.lock().unwrap();
    assert!(
        record.sync_ids.len() >= 2,
        "the second daemon must subscribe"
    );
    assert!(
        record.ticket_calls >= 2,
        "the gateway must ask Central again"
    );
    assert!(
        record
            .issued_tokens
            .iter()
            .skip(1)
            .any(|ticket| ticket != &record.issued_tokens[0])
    );
}

async fn drain_and_check_outputs(
    scene: &mut CentralFeedsScene,
    mut lines: Vec<String>,
    peer_keys: &[&str],
) {
    let guard = scene.guard;
    scene.gateway().signal(Signal::TERM);
    assert!(scene.gateway().exit_status(&guard).await.success());
    scene.daemon.signal(Signal::TERM);
    assert!(scene.daemon.exit_status(&guard).await.success());
    lines.append(&mut scene.gateway().seen);
    lines.append(&mut scene.daemon.seen);
    let record = scene.feeds.record.lock().unwrap();
    let leaks = lines
        .iter()
        .filter(|line| {
            [
                MACHINE_TOKEN,
                PERSON_BEARER,
                PERSON_BEARER_V2,
                OTHER_TICKET,
                "PRIVATE KEY",
            ]
            .into_iter()
            .chain(peer_keys.iter().copied())
            .chain(record.issued_tokens.iter().map(String::as_str))
            .any(|secret| line.contains(secret))
        })
        .count();
    println!("TOTAL_LEAKS={leaks} lines={}", lines.len());
    assert_eq!(leaks, 0);
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("gateway-ready socket="))
            .count(),
        1
    );
}

async fn assert_target_changes_refused(scene: &mut CentralFeedsScene) {
    // Each invalid edit also offers a newer peer. Installing it before validating the
    // target would retire the live pin and make the later generation-2 reload regress.
    type RefusedEdit = (&'static str, fn(&mut RemoteLinkConfig));
    let cases: [RefusedEdit; 4] = [
        (
            "gateway-reload-refused reason=the gateway socket changed",
            |config| {
                config.socket.set_file_name("different-socket");
            },
        ),
        (
            "gateway-reload-refused reason=the machine id changed",
            |config| {
                config.machine_id = config.peer.as_ref().unwrap().identity_key_id;
            },
        ),
        (
            "gateway-reload-refused reason=the endpoint changed",
            |config| {
                config.endpoint.endpoint_id = "different-endpoint".to_owned();
            },
        ),
        (
            "gateway-ticket-refresh-refused reason=the ticket source changed",
            |config| {
                config.central_person_link = None;
                config.workspace_ticket = Some(WorkspaceTicketText(OTHER_TICKET.to_owned()));
            },
        ),
    ];
    let guard = scene.guard;
    for (reason, change) in cases {
        scene.propose_gateway_reload(|config| {
            config.peer.as_mut().unwrap().generation = 3;
            change(config);
        });
        scene.gateway().line_starting(reason, &guard).await;
    }
    assert!(
        !scene
            .gateway()
            .seen
            .iter()
            .any(|line| line.starts_with("gateway-peer-reloaded")
                || line.starts_with("gateway-central-bearer-reload-queued"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_gateway_redials_after_daemon_peer_rotation_and_refuses_generation_rollback() {
    let mut scene = CentralFeedsScene::serving().await;
    let guard = scene.guard;
    let inode = std::fs::metadata(&scene.socket).unwrap().ino();
    let original = scene.gateway_peer();
    assert_eq!(original.generation, 1);
    assert_fresh_page(&scene, inode).await;
    assert_target_changes_refused(&mut scene).await;
    assert_fresh_page(&scene, inode).await;

    let lines = stop_first_daemon(&mut scene).await;
    let rotated = scene.restart_rotated_peer().await;
    assert_ne!(rotated.address.port(), original.address.port());
    assert!(rotated.public_key_base64 != original.public_key_base64);
    scene.propose_gateway_reload(|config| config.peer = Some(rotated.clone()));
    scene
        .gateway()
        .line_starting("gateway-peer-reloaded generation=2", &guard)
        .await;
    expect_recovery(&mut scene).await;
    assert_fresh_page(&scene, inode).await;

    // A rejected peer must also leave the bearer alone. The fixture refuses this other
    // bearer, and the gateway may not even queue it for the asynchronous reloader.
    scene.propose_gateway_reload(|config| {
        config
            .central_person_link
            .as_mut()
            .unwrap()
            .bearer_token
            .as_mut()
            .unwrap()
            .0 = PERSON_BEARER_V2.to_owned();
    });
    scene
        .gateway()
        .line_starting(
            "gateway-reload-refused reason=the peer generation regressed",
            &guard,
        )
        .await;
    assert_fresh_page(&scene, inode).await;
    let listed = scene
        .call("session_list", json!({ "titleFilter": "parser" }))
        .await;
    assert_eq!(listed["sessions"][0]["sessionId"], FORTY);
    assert_eq!(
        scene
            .gateway()
            .seen
            .iter()
            .filter(|line| line.starts_with("gateway-central-bearer-reload-queued"))
            .count(),
        1
    );

    drain_and_check_outputs(
        &mut scene,
        lines,
        &[&original.public_key_base64, &rotated.public_key_base64],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_gateway_refuses_restarted_daemon_new_ephemeral_key_until_peer_pin_rotates() {
    let mut scene = CentralFeedsScene::serving().await;
    let guard = scene.guard;
    let inode = std::fs::metadata(&scene.socket).unwrap().ino();
    let original = scene.gateway_peer();
    assert_eq!(original.generation, 1);
    assert_fresh_page(&scene, inode).await;

    let lines = stop_first_daemon(&mut scene).await;
    let rotated = scene.restart_same_address_new_ephemeral_key().await;
    assert_eq!(rotated.address, original.address);
    assert_eq!(rotated.generation, 2);
    assert!(rotated.public_key_base64 != original.public_key_base64);

    // A timeout alone would also pass if the replacement never listened.
    let after_loss = scene.gateway().seen.len();
    scene
        .gateway()
        .line_starting(
            "gateway-link reconnect-dial-refused reason=handshake refused ([PinMismatch",
            &guard,
        )
        .await;
    assert!(scene.router.snapshot().calls.is_empty());
    assert!(!scene.gateway().seen.iter().skip(after_loss).any(|line| {
        line.starts_with("gateway-link ticket-accepted")
            || line.starts_with("gateway-link reconnected")
            || line.starts_with("gateway-peer-reloaded")
    }));

    scene.propose_gateway_reload(|config| config.peer = Some(rotated.clone()));
    scene
        .gateway()
        .line_starting("gateway-peer-reloaded generation=2", &guard)
        .await;
    expect_recovery(&mut scene).await;
    assert_fresh_page(&scene, inode).await;
    drain_and_check_outputs(
        &mut scene,
        lines,
        &[&original.public_key_base64, &rotated.public_key_base64],
    )
    .await;
}
