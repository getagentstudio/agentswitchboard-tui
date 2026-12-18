use super::{BrokerReloadRefusal, evaluate_broker_reload};
use crate::remote::{
    person_link_settings::PersonLinkUrl,
    remote_cli_config::{GatewayLinkMode, GatewayTicketSource, RouterBrokerGatewayConfig},
};
use agentstudio_link_core::{PeerIdentityAlgorithm, PeerIdentityRecord};
use agentstudio_link_wire::WorkspaceTicketBytes;
use workspace_ids::WorkspaceId;

const FIRST: &str = "01900000-0000-7000-8000-000000000050";
const SECOND: &str = "01900000-0000-7000-8000-000000000051";

fn broker_target() -> RouterBrokerGatewayConfig {
    RouterBrokerGatewayConfig {
        person_id: FIRST.parse().unwrap(),
        #[cfg(debug_assertions)]
        router_root: None,
    }
}

fn link_url(host: &str) -> PersonLinkUrl {
    PersonLinkUrl::parse(&format!("wss://{host}/v1/organizations/{FIRST}/ws/cli")).unwrap()
}

fn broker_mode(workspace_ids: Option<Vec<WorkspaceId>>) -> GatewayLinkMode {
    GatewayLinkMode::RouterBroker {
        broker: broker_target(),
        url: link_url("central.example"),
        workspace_ids,
    }
}

fn reload(
    current: Option<Vec<WorkspaceId>>,
    next: GatewayLinkMode,
) -> Result<(), BrokerReloadRefusal> {
    evaluate_broker_reload(
        &broker_target(),
        &link_url("central.example"),
        &current,
        &next,
    )
}

#[test]
fn unchanged_scope_accepts_all_or_selected_workspaces() {
    assert_eq!(reload(None, broker_mode(None)), Ok(()));
    let selected = Some(vec![FIRST.parse().unwrap()]);
    assert_eq!(reload(selected.clone(), broker_mode(selected)), Ok(()));
}

#[test]
fn changing_or_reordering_the_requested_workspaces_is_refused() {
    let scope = |ids: &[&str]| {
        Some(
            ids.iter()
                .map(|id| id.parse().unwrap())
                .collect::<Vec<WorkspaceId>>(),
        )
    };
    for (current, next) in [
        (None, scope(&[FIRST])),
        (scope(&[FIRST]), None),
        (scope(&[FIRST]), scope(&[SECOND])),
        (scope(&[FIRST, SECOND]), scope(&[SECOND, FIRST])),
    ] {
        let refusal = reload(current, broker_mode(next)).unwrap_err();
        assert_eq!(refusal, BrokerReloadRefusal::WorkspaceScope);
        assert_eq!(
            refusal.to_string(),
            "gateway-reload-refused reason=the broker workspace scope changed"
        );
    }
}

#[test]
fn a_different_person_changes_the_broker_target() {
    let mut next = broker_mode(None);
    let GatewayLinkMode::RouterBroker { broker, .. } = &mut next else {
        panic!()
    };
    broker.person_id = SECOND.parse().unwrap();
    let refusal = reload(None, next).unwrap_err();
    assert_eq!(refusal, BrokerReloadRefusal::BrokerTarget);
    assert_eq!(
        refusal.to_string(),
        "gateway-reload-refused reason=the broker target changed"
    );
}

#[cfg(debug_assertions)]
#[test]
fn a_different_router_root_changes_the_broker_target() {
    let mut next = broker_mode(None);
    let GatewayLinkMode::RouterBroker { broker, .. } = &mut next else {
        panic!()
    };
    broker.router_root = Some("/private/other-router".into());
    assert_eq!(reload(None, next), Err(BrokerReloadRefusal::BrokerTarget));
}

#[test]
fn a_different_person_link_url_changes_the_central_target() {
    let mut next = broker_mode(None);
    let GatewayLinkMode::RouterBroker { url, .. } = &mut next else {
        panic!()
    };
    *url = link_url("other.example");
    let refusal = reload(None, next).unwrap_err();
    assert_eq!(refusal, BrokerReloadRefusal::CentralTarget);
    assert_eq!(
        refusal.to_string(),
        "gateway-ticket-refresh-refused reason=the central link target changed"
    );
}

#[test]
fn broker_peer_refuses_switch_to_static_pin() {
    let peer = PeerIdentityRecord {
        algorithm: PeerIdentityAlgorithm::MlDsa65,
        public_key: vec![9; 1952],
        identity_key_id: FIRST.parse().unwrap(),
        generation: 1,
        machine_id: FIRST.parse().unwrap(),
        organization_id: SECOND.parse().unwrap(),
        address: ([127, 0, 0, 1], 4100).into(),
        not_after_unix_ms: 1_796_694_600_000,
    };
    let next = GatewayLinkMode::Static {
        peer,
        ticket_source: GatewayTicketSource::ConfigFile(
            WorkspaceTicketBytes::new(b"ticket".to_vec()).unwrap(),
        ),
    };
    let refusal = reload(None, next).unwrap_err();
    assert_eq!(refusal, BrokerReloadRefusal::PeerSource);
    assert_eq!(
        refusal.to_string(),
        "gateway-reload-refused reason=the peer source changed"
    );
}
