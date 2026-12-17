//! The signed driver supplies its separate gateway, relay and UI artifacts.
use crate::cli_process_scene::{CliProcessScene, PinnedKey};
use crate::live_link_scene::{FORTY, QUIET};
use agentstudio_gateway::remote::remote_cli_config::StagedPeerPolicy;
use rustix::process::Signal;
use std::process::Command;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via verify-p2-1-launcher-gateway-chain.ts with signed artifacts"]
async fn signed_launcher_picker_chain() {
    let hash = std::env::var("PICKER_RELAY_HASH").unwrap();
    for policy in ["launcher-only", "staged-pin"] {
        let mut scene = CliProcessScene::launch_configured(PinnedKey::Daemons, |config| {
            config.peer_auth = None;
            config.endpoint.endpoint_id = "claude-local".into();
            config.extra_endpoints = vec!["antigravity-local".into()];
            config.session_endpoints = [
                (FORTY.to_owned(), "claude-local".into()),
                (QUIET.to_owned(), "antigravity-local".into()),
            ]
            .into();
            if policy == "staged-pin" {
                config.staged_peer_policy = Some(StagedPeerPolicy {
                    identifier: "dev.shravansunder.test.agstui-relay".into(),
                    allowed_cdhash_hex: hash.clone(),
                });
            }
        })
        .await;
        assert_eq!(
            scene
                .gateway
                .line_starting("gateway-peer-auth=", &scene.guard)
                .await,
            policy
        );
        scene
            .gateway
            .line_starting("gateway-ready socket=", &scene.guard)
            .await;
        let mut command = Command::new(std::env::var_os("PICKER_BUN").unwrap());
        command
            .arg(std::env::var_os("PICKER_DRIVER").unwrap())
            .arg("--exercise")
            .arg(policy)
            .arg(&scene.socket);
        let result = tokio::task::spawn_blocking(move || command.status())
            .await
            .unwrap()
            .unwrap();
        assert!(result.success(), "driver failed in {policy}");
        if policy == "launcher-only" {
            for _ in 0..2 {
                scene
                    .gateway
                    .line_starting("gateway-peer-refused", &scene.guard)
                    .await;
            }
            assert!(scene.router.snapshot().calls.is_empty());
        } else {
            scene
                .gateway
                .line_starting("gateway-peer-refused", &scene.guard)
                .await;
            assert!(scene.central_list.calls() >= 2);
            let record = scene.router.snapshot();
            for id in [FORTY, QUIET] {
                assert!(
                    record
                        .calls_of("page")
                        .iter()
                        .any(|call| call.session_id.as_deref() == Some(id) && call.admitted)
                );
            }
        }
        scene.gateway.signal(Signal::TERM);
        assert!(scene.gateway.exit_status(&scene.guard).await.success());
        scene.daemon.signal(Signal::TERM);
        assert!(scene.daemon.exit_status(&scene.guard).await.success());
    }
}
