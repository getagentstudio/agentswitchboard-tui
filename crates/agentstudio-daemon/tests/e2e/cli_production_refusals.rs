//! Drive the compiled default-feature daemon with isolated synthetic inputs.
use crate::central_ticket_fixture::{Central, UTC_START_MS, workspace};
use crate::fixture_isolation::{isolated_config, isolated_path};
use crate::live_link_scene::{FORTY, target};
use crate::signed_process::{RunningProcess, fresh_gateway_program, peer_config, write_json};
use agentstudio_daemon::daemon_cli_config::DaemonCliConfig;
use agentstudio_gateway::remote::remote_cli_config::{
    RemoteEndpointConfig, RemoteLinkConfig, WorkspaceTicketText,
};
use agentstudio_link_quiche::TokioLinkClock;
use rustix::process::Signal;
use serde_json::{Value, json};
use std::path::Path;

fn base(dir: &Path, central: &Central) -> Value {
    isolated_path(dir);
    json!({
        "router":"127.0.0.1:0","bind":"127.0.0.1:0",
        "organization_id":central.organization.to_string(),"machine_id":central.machine_text(),
        "serving_generation":1,"utc_origin_unix_ms":UTC_START_MS,
        "peer_public_key_out":dir.canonicalize().unwrap().join("daemon-peer.pub.json"),
        "central_person_authority_link":{
            "url":format!("wss://127.0.0.1:1/v1/organizations/{}/ws/cli",central.organization),
            "person_id":central.persons[0].to_string()
        }
    })
}
fn launch(dir: &Path, value: &Value, env: &[(&str, &str)]) -> RunningProcess {
    let path = dir.join("daemon.json");
    isolated_config(&serde_json::from_value::<DaemonCliConfig>(value.clone()).unwrap());
    write_json(&path, value);
    RunningProcess::spawn_with_env(
        "agentstudio-daemon",
        Path::new(env!("CARGO_BIN_EXE_agentstudio-daemon")),
        &["--config", path.to_str().unwrap()],
        env,
    )
}

#[tokio::test]
async fn compiled_default_rejects_staging_retired_keys_and_unsafe_environment_before_startup() {
    let guard = TokioLinkClock::starting_now(UTC_START_MS);
    let tmp = tempfile::tempdir().unwrap();
    let central = Central::new();
    let input = base(tmp.path(), &central);
    let mut static_config = input.clone();
    static_config["central_person_authority_link"] = Value::Null;
    static_config["key_set_generation"] = 1.into();
    static_config["verifying_keys"] = json!([]);
    static_config["authority_fence"] = json!({"feed_epoch":null,"organization_revision":null,
        "person_revisions":{},"workspace_auth_epochs":[],"allowance_generations":{},"removed_kids":[],"daemon_identity_generation":1});
    let mut machine = input.clone();
    machine["central_person_authority_link"] = Value::Null;
    machine["central_authority_link"] = json!({"url":format!("ws://127.0.0.1:1/v1/organizations/{}/link",central.organization),"machine_token":"fixture"});
    let mut person = input.clone();
    person["central_person_authority_link"]["url"] = format!(
        "ws://127.0.0.1:1/v1/organizations/{}/ws/cli",
        central.organization
    )
    .into();
    let mut file = input.clone();
    file["central_person_authority_link"]["bearer_file"] = json!(tmp.path().join("fixture"));
    let mut log = input.clone();
    log["session_log_path"] = json!(tmp.path().join("log"));
    let mut table = input.clone();
    table["sessions"] = json!({"session":workspace(0).to_string()});
    let mut certificate = input.clone();
    certificate["cert_pem_path"] = "/tmp/retired.crt".into();
    let mut private_key = input.clone();
    private_key["key_pem_path"] = "/tmp/retired.key".into();
    for (config, reason) in [
        (certificate, "cert_pem_path is retired"),
        (private_key, "key_pem_path is retired"),
        (static_config, "ConfigFile authority requires"),
        (machine, "Machine-Link URL"),
        (person, "invalid Person-Link URL"),
        (file, "bearer_file requires"),
        (log, "session_log_path requires"),
        (table, "sessions requires"),
    ] {
        let mut daemon = launch(tmp.path(), &config, &[]);
        assert!(!daemon.exit_status(&guard).await.success());
        assert!(
            daemon
                .seen
                .iter()
                .any(|line| line == "daemon-build staged=none")
        );
        assert!(
            daemon.seen.iter().any(|line| line.contains(reason)),
            "missing {reason}"
        );
    }
    for var in [
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "SSLKEYLOGFILE",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ] {
        let mut daemon = launch(tmp.path(), &input, &[(var, "secret-canary")]);
        assert!(!daemon.exit_status(&guard).await.success());
        assert!(daemon.seen.iter().any(|line| line.ends_with(var)));
        assert!(
            daemon
                .seen
                .iter()
                .all(|line| !line.contains("secret-canary") && !line.contains("daemon-ready"))
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfigured_person_feed_listens_but_rejects_a_real_gateway_ticket() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = tmp.path();
    let central = Central::new();
    let input = base(dir, &central);
    let guard = TokioLinkClock::starting_now(UTC_START_MS);
    let mut daemon = launch(dir, &input, &[("NO_PROXY", "*")]);
    let address = daemon
        .line_starting("daemon-ready addr=", &guard)
        .await
        .parse()
        .unwrap();
    assert_eq!(daemon.printed("daemon-build staged=", &guard).await, "none");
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
    let default_program = fresh_gateway_program();
    let fixture_args = ["--fixture-socket", config.socket.to_str().unwrap()];
    let mut fixture = RunningProcess::spawn("agentstudio-gateway", &default_program, &fixture_args);
    assert!(!fixture.exit_status(&guard).await.success());
    assert!(
        fixture
            .seen
            .iter()
            .any(|line| line.contains("fixture-socket requires a fixture-gateway build"))
    );
    assert!(
        !fixture
            .seen
            .iter()
            .any(|line| line.starts_with("gateway-ready"))
    );
    assert!(!config.socket.exists());
    let args = ["--remote-link", path.to_str().unwrap()];
    let mut refused = RunningProcess::spawn("agentstudio-gateway", &default_program, &args);
    assert!(!refused.exit_status(&guard).await.success());
    assert!(
        refused
            .seen
            .iter()
            .any(|line| line == "gateway-build staged=none")
    );
    assert!(
        refused
            .seen
            .iter()
            .any(|line| line.contains("peer requires a staged build"))
    );
    assert!(
        !refused
            .seen
            .iter()
            .any(|line| line.starts_with("gateway-ready"))
    );
    assert!(!config.socket.exists());
    for name in [
        "SSL_CERT_DIR",
        "SSL_CERT_FILE",
        "SSLKEYLOGFILE",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ] {
        let mut refused = RunningProcess::spawn_with_env(
            "agentstudio-gateway",
            &default_program,
            &args,
            &[(name, "secret-canary")],
        );
        assert!(!refused.exit_status(&guard).await.success());
        assert!(refused.seen.iter().any(|line| line.ends_with(name)));
        assert!(
            refused
                .seen
                .iter()
                .all(|line| !line.contains("secret-canary"))
        );
    }
    // The default gateway refused the file pin. Only a staged gateway may exercise
    // the default daemon's independent workspace-ticket refusal.
    let mut gateway = RunningProcess::spawn(
        "agentstudio-gateway",
        &crate::signed_process::gateway_program(true),
        &["--remote-link", path.to_str().unwrap()],
    );
    let refusal = gateway
        .line_starting("gateway-link-refused stage=ticket", &guard)
        .await;
    assert!(refusal.contains("AuthorityUnavailable"));
    assert!(!gateway.exit_status(&guard).await.success());
    fresh_gateway_program();
    daemon.signal(Signal::TERM);
    assert!(daemon.exit_status(&guard).await.success());
    assert!(
        !daemon
            .seen
            .iter()
            .any(|line| line.contains("authority-ready"))
    );
}
