//! Compiled default builds must refuse staged inputs before serving.
use crate::central_ticket_fixture::{Central, UTC_START_MS};
use crate::fixture_isolation::{isolated_config, isolated_path};
use crate::live_link_scene::{FORTY, target};
use crate::signed_process::{RunningProcess, fresh_gateway_program, peer_config, write_json};
use agentstudio_link_quiche::TokioLinkClock;
use serde_json::{Value, json};
use std::path::Path;

/// Ordinary shell TLS and proxy settings. They never decide a refusal: TLS uses
/// the platform verifier and no HTTP client reads proxy variables.
const SHELL_SETTINGS: [&str; 8] = [
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SSLKEYLOGFILE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "ssl_cert_file",
];

/// The refusal line a process printed, with no canary and no environment complaint.
async fn refusal(mut process: RunningProcess, guard: &TokioLinkClock, prefix: &str) -> String {
    assert!(!process.exit_status(guard).await.success());
    assert!(
        process
            .seen
            .iter()
            .all(|line| !line.contains("secret-canary") && !line.contains("environment")),
        "{:?}",
        process.seen
    );
    process
        .seen
        .iter()
        .find(|line| line.starts_with(prefix))
        .cloned()
        .unwrap_or_else(|| panic!("missing {prefix}: {:?}", process.seen))
}

async fn assert_refused(mut process: RunningProcess, guard: &TokioLinkClock, reason: &str) {
    assert!(!process.exit_status(guard).await.success());
    assert!(
        process
            .seen
            .iter()
            .all(|line| !line.contains("secret-canary")
                && !line.contains("daemon-ready")
                && !line.contains("gateway-ready"))
    );
    assert!(
        process.seen.iter().any(|line| line.contains(reason)),
        "missing {reason}: {:?}",
        process.seen
    );
}

fn launch(dir: &Path, value: &Value, env: &[(&str, &str)]) -> RunningProcess {
    let path = dir.join("daemon.json");
    isolated_config(&serde_json::from_value(value.clone()).unwrap());
    write_json(&path, value);
    RunningProcess::spawn_with_env(
        "agentstudio-daemon",
        Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon")),
        &["--config", path.to_str().unwrap()],
        env,
    )
}

#[tokio::test]
async fn compiled_default_rejects_staging_and_retired_keys_whatever_the_shell_tls_settings() {
    let guard = TokioLinkClock::starting_now(UTC_START_MS);
    let tmp = tempfile::tempdir().unwrap();
    let central = Central::new();

    let dir = tmp.path();
    isolated_path(dir);
    let direct = json!({
        "bind":"127.0.0.1:0", "router":"127.0.0.1:0",
        "organization_id":central.organization.to_string(), "machine_id":central.machine_text()
    });
    let mut cases = vec![(direct.clone(), "router requires a staged build")];
    let input = if cfg!(debug_assertions) {
        let mut broker = direct;
        broker.as_object_mut().unwrap().remove("router");
        broker["router_broker"] = json!({"router_root": dir});
        let competing = "give exactly one ticket authority source";
        let machine = json!({
            "url": format!("wss://127.0.0.1:1/v1/organizations/{}/link", central.organization),
            "machine_token": "fixture"
        });
        let person = json!({
            "url": format!("wss://127.0.0.1:1/v1/organizations/{}/ws/cli", central.organization),
            "person_id": central.persons[0].to_string()
        });
        for (field, value, reason) in [
            (
                "cert_pem_path",
                json!(dir.join("retired.crt")),
                "cert_pem_path is retired",
            ),
            (
                "key_pem_path",
                json!(dir.join("retired.key")),
                "key_pem_path is retired",
            ),
            (
                "bind",
                json!("0.0.0.0:0"),
                "non-loopback bind addresses are refused",
            ),
            (
                "peer_public_key_out",
                json!(dir.join("peer.json")),
                "not peer_public_key_out",
            ),
            (
                "serving_generation",
                json!(1),
                "router_broker assigns the serving generation",
            ),
            ("central_authority_link", machine, competing),
            ("central_person_authority_link", person, competing),
            ("key_set_generation", json!(1), competing),
            (
                "sessions",
                json!({"session": crate::central_ticket_fixture::workspace(0).to_string()}),
                competing,
            ),
            ("session_log_path", json!(dir.join("log")), competing),
        ] {
            let mut config = broker.clone();
            config[field] = value;
            cases.push((config, reason));
        }
        broker
    } else {
        // Release has no router_root override. Never let a fixture resolve the user's broker.
        let mut clock = direct.clone();
        clock["utc_origin_unix_ms"] = 0.into();
        cases.push((clock, "utc_origin_unix_ms requires a staged build"));
        direct
    };
    for (config, reason) in cases {
        let mut daemon = launch(dir, &config, &[]);
        assert_eq!(daemon.printed("daemon-build staged=", &guard).await, "none");
        assert_refused(daemon, &guard, reason).await;
    }
    // Each setting leaves the outcome exactly as the bare launch decides it.
    let baseline = refusal(launch(dir, &input, &[]), &guard, "daemon-refused").await;
    for name in SHELL_SETTINGS {
        let daemon = launch(dir, &input, &[(name, "secret-canary")]);
        assert_eq!(
            refusal(daemon, &guard, "daemon-refused").await,
            baseline,
            "{name}"
        );
    }
}

#[tokio::test]
async fn default_gateway_refuses_fixture_socket_and_peer_whatever_the_shell_tls_settings() {
    let tmp = tempfile::tempdir().unwrap();
    isolated_path(tmp.path());
    let socket = tmp.path().join("gw.sock");
    let path = tmp.path().join("gateway.json");
    let central = Central::new();
    let record = central.record(&[7; 1952], 1, "127.0.0.1:0".parse().unwrap());
    let endpoint = target(FORTY).endpoint;
    write_json(
        &path,
        &json!({
            "socket":socket, "endpoint":{"service_id":endpoint.service_id,"endpoint_id":endpoint.endpoint_id},
            "machine_id":central.machine_text(), "peer":peer_config(&record)
        }),
    );
    let guard = TokioLinkClock::starting_now(UTC_START_MS);
    let program = fresh_gateway_program();
    let args = ["--remote-link", path.to_str().unwrap()];
    for (arguments, reason) in [
        (
            ["--fixture-socket", socket.to_str().unwrap()],
            "fixture-socket requires a fixture-gateway build",
        ),
        (args, "peer requires a staged build"),
    ] {
        let mut gateway = RunningProcess::spawn("agentstudio-gateway", &program, &arguments);
        assert_eq!(
            gateway.printed("gateway-build staged=", &guard).await,
            "none"
        );
        assert_refused(gateway, &guard, reason).await;
        assert!(!socket.exists());
    }
    for name in SHELL_SETTINGS {
        let gateway = RunningProcess::spawn_with_env(
            "agentstudio-gateway",
            &program,
            &args,
            &[(name, "secret-canary")],
        );
        assert_eq!(
            refusal(gateway, &guard, "gateway-refused").await,
            "gateway-refused reason=peer requires a staged build",
            "{name}"
        );
        assert!(!socket.exists());
    }
}
