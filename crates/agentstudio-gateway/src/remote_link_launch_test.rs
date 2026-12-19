use crate::remote::remote_cli_config::parse_remote_link_config;
use crate::remote_reload_loop::{ReloadRefusal, static_reload_target};

#[test]
fn static_peer_refuses_switch_to_router_broker() {
    let id = "01900000-0000-7000-8000-000000000050";
    let config = serde_json::json!({
        "socket": "/private/gateway.sock", "machine_id": id,
        "endpoint": {"service_id": id, "endpoint_id": "codex-local"},
        "router_broker": {"person_id": id},
        "central_person_link": {"url": format!("wss://central.example/v1/organizations/{id}/ws/cli")}
    });
    let next = parse_remote_link_config(&config.to_string()).unwrap();
    let refusal = static_reload_target(next.mode).err().unwrap();
    assert!(matches!(refusal, ReloadRefusal::PeerSource));
    assert_eq!(
        refusal.to_string(),
        "gateway-reload-refused reason=the peer source changed"
    );
}
