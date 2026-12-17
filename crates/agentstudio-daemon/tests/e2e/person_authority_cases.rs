//! Person-Link authority journeys through the same signed processes and fake Router.
use super::{
    CentralFeedsScene, FORTY, MACHINE_TOKEN, PERSON_BEARER, Signal, live_revocation, read_newest,
};
use crate::central_link_fixture::person_feed_fixture::TOKENS;
use agentstudio_daemon::daemon_cli_config::{CentralMachineLinkConfig, MachineTokenText};
use central_link_protocol::PersonLinkCloseCode;

const READY: &str = "daemon-central-authority-ready sync=";
const LOST: &str = "daemon-central-authority-lost reason=";
const WAITING: &str = "daemon-central-credential reason=waiting-for-fresh-credential";

async fn start() -> CentralFeedsScene {
    let mut scene = CentralFeedsScene::person_feed(false, false).await;
    scene.start_gateway().await;
    assert_eq!(
        scene
            .daemon
            .printed("daemon-build staged=", &scene.guard)
            .await,
        "staged-authority,staged-bearer-file"
    );
    assert_eq!(std::fs::metadata(scene.bearer_path()).unwrap().len(), 0);
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    check_attempts(&scene, &[0]);
    scene
}
fn check_attempts(scene: &CentralFeedsScene, expected: &[usize]) {
    let record = scene.feeds.record.lock().unwrap();
    assert_eq!(record.authority.attempts, expected);
    assert_eq!(record.authority.machine, 0);
    assert_eq!(record.authority.replays, 0);
}
fn reload(scene: &CentralFeedsScene, index: usize) {
    std::fs::write(scene.bearer_path(), TOKENS[index]).unwrap();
    scene.daemon.signal(Signal::HUP);
}
async fn close(scene: &mut CentralFeedsScene, code: u16, expected_reason: &str) {
    scene.feeds.close_feed.send_replace(code);
    assert_eq!(
        scene.daemon.line_starting(LOST, &scene.guard).await,
        expected_reason
    );
}
async fn refresh(scene: &mut CentralFeedsScene) {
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
    assert_eq!(read_newest(scene, FORTY).await["kind"], "ok");
}
async fn finish(mut scene: CentralFeedsScene, attempts: &[usize], refused: usize) {
    let guard = scene.guard;
    if let Some(gateway) = &mut scene.gateway {
        gateway.signal(Signal::TERM);
        assert!(gateway.exit_status(&guard).await.success());
    }
    scene.daemon.signal(Signal::TERM);
    assert!(scene.daemon.exit_status(&guard).await.success());
    check_attempts(&scene, attempts);
    let record = scene.feeds.record.lock().unwrap();
    assert_eq!(record.refused_upgrades, refused);
    let lines = scene
        .daemon
        .seen
        .iter()
        .chain(scene.gateway.iter().flat_map(|g| &g.seen));
    let leaks = lines
        .filter(|line| {
            TOKENS
                .into_iter()
                .chain([MACHINE_TOKEN, PERSON_BEARER])
                .chain(record.issued_tokens.iter().map(String::as_str))
                .any(|secret| line.contains(secret))
        })
        .count();
    println!(
        "TOTAL_LEAKS={leaks} machine={} replays={}",
        record.authority.machine, record.authority.replays
    );
    assert_eq!(leaks, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_person_authority_bootstrap_live_revocation_and_zero_machine_link_dials() {
    live_revocation(start().await).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_person_authority_1011_fences_waits_passively_and_recovers_on_sighup() {
    let mut scene = start().await;
    let initial = scene.daemon.printed(READY, &scene.guard).await;
    close(&mut scene, 1011, "closed-1011").await;
    let reads = scene.router.snapshot().calls_of("page").len();
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "notFound");
    assert_eq!(scene.router.snapshot().calls_of("page").len(), reads);
    scene.daemon.line_starting(WAITING, &scene.guard).await;
    check_attempts(&scene, &[0]);
    reload(&scene, 1);
    let next = scene.daemon.line_starting(READY, &scene.guard).await;
    assert_ne!(initial, next);
    assert_eq!(std::fs::metadata(scene.bearer_path()).unwrap().len(), 0);
    refresh(&mut scene).await;
    finish(scene, &[0, 1], 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_person_authority_sighup_while_ready_skips_and_spent_replay_a_b_a_does_not_dial() {
    let mut scene = start().await;
    reload(&scene, 1);
    scene
        .daemon
        .line_starting(
            "daemon-reload-skipped reason=person-authority-feed-already-ready",
            &scene.guard,
        )
        .await;
    check_attempts(&scene, &[0]);
    assert!(std::fs::read(scene.bearer_path()).unwrap() == TOKENS[1].as_bytes());
    let reconnect = PersonLinkCloseCode::Reconnect.code();
    close(&mut scene, reconnect, "closed-4104").await;
    scene.daemon.signal(Signal::HUP);
    scene.daemon.line_starting(READY, &scene.guard).await;
    check_attempts(&scene, &[0, 1]);
    close(&mut scene, reconnect, "closed-4104").await;
    reload(&scene, 0);
    scene
        .daemon
        .line_starting(
            "daemon-central-credential reason=already-spent",
            &scene.guard,
        )
        .await;
    assert_eq!(std::fs::metadata(scene.bearer_path()).unwrap().len(), 0);
    check_attempts(&scene, &[0, 1]);
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "notFound");
    reload(&scene, 2);
    scene.daemon.line_starting(READY, &scene.guard).await;
    refresh(&mut scene).await;
    finish(scene, &[0, 1, 2], 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_person_authority_scope_person_mismatch_and_not_permitted_halt_passively() {
    let mut scene = CentralFeedsScene::person_feed(true, false).await;
    assert_eq!(
        scene.daemon.printed(LOST, &scene.guard).await,
        "scope-person-mismatch"
    );
    assert!(!scene.daemon.seen.iter().any(|line| line.starts_with(READY)));
    check_attempts(&scene, &[0]);
    // Close the next accepted subscription for policy before it can publish Ready.
    scene.feeds.record.lock().unwrap().authority.reject_next = true;
    reload(&scene, 1);
    assert_eq!(
        scene.daemon.line_starting(LOST, &scene.guard).await,
        "closed-1008"
    );
    check_attempts(&scene, &[0, 1]);
    assert!(!scene.daemon.seen.iter().any(|line| line.starts_with(READY)));
    reload(&scene, 2);
    scene.start_gateway().await;
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    finish(scene, &[0, 1, 2], 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_person_authority_sighup_refuses_source_or_target_switch_and_leaks_nothing() {
    let mut scene = start().await;
    let url = scene.feeds.machine_link_url(&scene.central);
    let other = scene.central.persons[1].to_string();
    scene.reload_daemon(|config| {
        config
            .central_person_authority_link
            .as_mut()
            .unwrap()
            .person_id = other
    });
    scene
        .daemon
        .line_starting(
            "daemon-reload-refused reason=the central link target changed",
            &scene.guard,
        )
        .await;
    scene.reload_daemon(|config| {
        config.central_person_authority_link = None;
        config.central_authority_link = Some(CentralMachineLinkConfig {
            url,
            machine_token: MachineTokenText(MACHINE_TOKEN.into()),
        });
    });
    scene
        .daemon
        .line_starting(
            "daemon-reload-refused reason=the authority source changed",
            &scene.guard,
        )
        .await;
    assert_eq!(read_newest(&scene, FORTY).await["kind"], "ok");
    finish(scene, &[0], 0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_person_authority_transient_503_single_shot_and_429_cooldown_no_early_redial() {
    let mut scene = CentralFeedsScene::person_feed(false, true).await;
    assert_eq!(
        scene.daemon.printed(LOST, &scene.guard).await,
        "upgrade-refused-503"
    );
    scene.daemon.printed(WAITING, &scene.guard).await;
    let guard = scene.guard;
    let gateway = scene.launch_gateway();
    gateway
        .line_starting("gateway-link-refused stage=ticket", &guard)
        .await;
    assert!(!gateway.exit_status(&guard).await.success());
    let gateway = scene.gateway.take().unwrap();
    assert!(!gateway.seen.iter().any(|line| {
        TOKENS
            .into_iter()
            .chain([MACHINE_TOKEN, PERSON_BEARER])
            .chain(
                scene
                    .feeds
                    .record
                    .lock()
                    .unwrap()
                    .issued_tokens
                    .iter()
                    .map(String::as_str),
            )
            .any(|secret| line.contains(secret))
    }));
    check_attempts(&scene, &[0]);
    reload(&scene, 1);
    assert_eq!(
        scene.daemon.line_starting(LOST, &scene.guard).await,
        "upgrade-refused-429"
    );
    assert_eq!(
        scene
            .daemon
            .seen
            .iter()
            .filter_map(|line| line.strip_prefix("daemon-central-acquire previous="))
            .collect::<Vec<_>>(),
        ["Initial", "CentralUnavailable503", "Initial"]
    );
    reload(&scene, 2);
    scene
        .daemon
        .line_starting(
            "daemon-reload-skipped reason=person-authority-cooldown",
            &scene.guard,
        )
        .await;
    assert!(std::fs::read(scene.bearer_path()).unwrap() == TOKENS[2].as_bytes());
    finish(scene, &[0, 1], 2).await;
}
