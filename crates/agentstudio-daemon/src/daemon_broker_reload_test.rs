use super::evaluate_broker_reload;
use crate::daemon_cli_config::{DaemonLaunchMode, parse_daemon_config};
use serde_json::json;

fn broker_config() -> serde_json::Value {
    json!({
        "bind": "127.0.0.1:0",
        "machine_id": "01900000-0000-7000-8000-000000000001",
        "organization_id": "01900000-0000-7000-8000-000000000002",
        "router_broker": {}
    })
}

#[track_caller]
fn assert_reload(next_config: &serde_json::Value, expected: Result<(), &'static str>) {
    let current = parse_daemon_config(&broker_config().to_string()).unwrap();
    let DaemonLaunchMode::RouterBroker(broker) = &current.mode else {
        panic!("expected broker launch");
    };
    let next = parse_daemon_config(&next_config.to_string()).unwrap();
    assert_eq!(
        evaluate_broker_reload(&current, broker, &next),
        expected,
        "{next_config}"
    );
}

#[test]
fn broker_reload_preserves_the_bound_target() {
    let config = broker_config();
    assert_reload(&config, Ok(()));
    for (field, value) in [
        ("bind", "127.0.0.1:4300"),
        ("machine_id", "01900000-0000-7000-8000-000000000003"),
        ("organization_id", "01900000-0000-7000-8000-000000000004"),
    ] {
        let mut changed = config.clone();
        changed[field] = value.into();
        assert_reload(&changed, Err("the broker target changed"));
    }
}

#[cfg(debug_assertions)]
#[test]
fn broker_reload_refuses_a_different_router_root() {
    let mut changed = broker_config();
    changed["router_broker"]["router_root"] = "/private/other-router".into();
    assert_reload(&changed, Err("the broker target changed"));
}

#[cfg(feature = "staged-authority")]
#[test]
fn broker_reload_refuses_direct_authority() {
    let mut changed = broker_config();
    changed["router_broker"] = serde_json::Value::Null;
    changed["router"] = "127.0.0.1:4100".into();
    changed["central_authority_link"] = json!({
        "url": "wss://central.example/v1/organizations/01900000-0000-7000-8000-000000000002/link",
        "machine_token": "machine.token-1"
    });
    assert_reload(&changed, Err("the authority source changed"));
}
