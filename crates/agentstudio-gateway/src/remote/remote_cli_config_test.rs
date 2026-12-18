#![cfg(feature = "staged-authority")]
//! The gateway's remote-link config is parsed where it enters: a whole config maps onto the
//! record it dials, the ticket it presents and the sessions it may read; each way a config
//! is wrong is refused; and the ticket never appears in a debug print.

use super::*;
use crate::remote::link_session_addresses::LinkSessionAddresses as _;

/// A UUIDv7 from `tag` (synthetic fixture ids).
fn v7(tag: u8) -> Uuid {
    let mut bytes = [tag; 16];
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    Uuid::from_bytes(bytes)
}

const TICKET: &str = "wct1.synthetic-ticket-text";

fn config() -> RemoteLinkConfig {
    RemoteLinkConfig {
        extra_endpoints: vec![],
        session_endpoints: Default::default(),
        staged_peer_policy: None,
        peer_auth: None,
        socket: "/private/gateway/gateway.sock".into(),
        endpoint: RemoteEndpointConfig {
            service_id: "01900000-0000-7000-8000-000000000050".to_owned(),
            endpoint_id: "far-mac-0051".to_owned(),
        },
        machine_id: v7(0x41),
        router_broker: None,
        peer: Some(PeerRecordConfig {
            address: "127.0.0.1:4433".parse().unwrap(),
            public_key_base64: base64::engine::general_purpose::STANDARD.encode([9_u8; 1952]),
            identity_key_id: v7(0x51),
            generation: 2,
            machine_id: v7(0x41),
            organization_id: v7(0x31),
            not_after_unix_ms: 1_796_694_600_000,
        }),
        workspace_ticket: Some(WorkspaceTicketText(TICKET.to_owned())),
        central_person_link: None,
        central_session_list: Some("127.0.0.1:4200".parse().unwrap()),
        sessions: BTreeMap::from([("s-forty".to_owned(), 3)]),
        utc_origin_unix_ms: None,
    }
}

const BEARER: &str = "eyJhbGciOi.eyJzdWIi.c2ln";

/// The same gateway asking Central's Person-Link for its ticket and list.
fn central_config() -> RemoteLinkConfig {
    RemoteLinkConfig {
        workspace_ticket: None,
        central_session_list: None,
        central_person_link: Some(CentralPersonLinkConfig {
            url: format!("wss://central.example/v1/organizations/{}/ws/cli", v7(0x31)),
            bearer_token: Some(BearerTokenText(BEARER.to_owned())),
            bearer_file: None,
            workspace_ids: Some(vec![v7(0x55)]),
        }),
        sessions: BTreeMap::new(),
        ..config()
    }
}

fn config_ticket(launch: &RemoteLinkLaunch) -> &WorkspaceTicketBytes {
    match &launch.ticket_source {
        GatewayTicketSource::ConfigFile(ticket) => ticket,
        GatewayTicketSource::BrokerPersonLink { .. }
        | GatewayTicketSource::CentralPersonLink { .. } => panic!("not the config's ticket"),
    }
}

fn text(config: &RemoteLinkConfig) -> String {
    serde_json::to_string(config).unwrap()
}

#[test]
fn a_whole_config_maps_onto_the_record_the_ticket_and_the_readable_sessions() {
    // Act
    let launch = parse_remote_link_config(&text(&config())).unwrap();

    // Assert
    let GatewayPeerSource::Static(peer) = &launch.peer_source else {
        panic!("missing static peer")
    };
    assert_eq!(peer.address, "127.0.0.1:4433".parse().unwrap());
    assert_eq!(peer.public_key, vec![9_u8; 1952]);
    assert_eq!(peer.generation, 2);
    assert_eq!(peer.not_after_unix_ms, 1_796_694_600_000);
    assert_eq!(launch.machine_id.as_bytes(), v7(0x41).as_bytes());
    assert_eq!(config_ticket(&launch).as_bytes(), TICKET.as_bytes());
    assert_eq!(launch.endpoint.endpoint_id, "far-mac-0051");
    assert_eq!(
        launch.central_session_list,
        Some("127.0.0.1:4200".parse().unwrap())
    );
    let listed = SessionRef {
        endpoint: launch.endpoint.clone(),
        session_id: "s-forty".to_owned(),
    };
    let unlisted = SessionRef {
        session_id: "s-quiet".to_owned(),
        ..listed.clone()
    };
    assert_eq!(
        launch.sessions.link_session(&listed),
        Some(LinkSessionRef {
            session_id: "s-forty".to_owned(),
            history: 3,
        })
    );
    assert_eq!(launch.sessions.link_session(&unlisted), None);
}

#[test]
fn the_ticket_never_appears_in_a_debug_print() {
    let printed = format!("{:?}", config());

    assert!(!printed.contains(TICKET), "{printed}");
    assert!(printed.contains(&format!("<{} bytes>", TICKET.len())));
}

#[test]
fn a_person_link_config_asks_central_for_the_ticket_and_never_prints_the_bearer() {
    // Act
    let launch = parse_remote_link_config(&text(&central_config())).unwrap();

    // Assert
    let GatewayTicketSource::CentralPersonLink {
        settings,
        workspace_ids,
    } = &launch.ticket_source
    else {
        panic!("not Central's Person-Link");
    };
    assert_eq!(settings.url.organization().as_str(), v7(0x31).to_string());
    assert_eq!(
        settings.provider.configured_digest().unwrap().as_slice(),
        aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, BEARER.as_bytes()).as_ref()
    );
    assert_eq!(
        workspace_ids
            .as_ref()
            .map(|ids| ids.iter().map(ToString::to_string).collect::<Vec<_>>()),
        Some(vec![v7(0x55).to_string()])
    );
    assert_eq!(
        launch.central_machine_id().map(|id| id.to_string()),
        Some(v7(0x41).to_string())
    );
    assert!(launch.sessions.readable_sessions().is_empty());
    let printed = format!("{:?} {settings:?}", central_config());
    assert!(!printed.contains(BEARER), "{printed}");
}

#[test]
fn both_ticket_sources_or_neither_or_a_wrong_person_link_is_refused() {
    // Arrange
    let both = RemoteLinkConfig {
        workspace_ticket: config().workspace_ticket,
        ..central_config()
    };
    let neither = RemoteLinkConfig {
        central_person_link: None,
        ..central_config()
    };
    let beside_stand_in_list = RemoteLinkConfig {
        central_session_list: config().central_session_list,
        ..central_config()
    };
    let mut machine_link_url = central_config();
    if let Some(link) = machine_link_url.central_person_link.as_mut() {
        link.url = format!("wss://central.example/v1/organizations/{}/link", v7(0x31));
    }
    let mut spaced_bearer = central_config();
    if let Some(link) = spaced_bearer.central_person_link.as_mut() {
        link.bearer_token = Some(BearerTokenText("two words".to_owned()));
    }

    // Act
    let refused: Vec<_> = [
        both,
        neither,
        beside_stand_in_list,
        machine_link_url,
        spaced_bearer,
    ]
    .iter()
    .map(|config| parse_remote_link_config(&text(config)).err())
    .collect();

    // Assert
    assert!(
        matches!(
            refused.as_slice(),
            [
                Some(RemoteLinkConfigError::TicketSourceAmbiguous),
                Some(RemoteLinkConfigError::TicketSourceAmbiguous),
                Some(RemoteLinkConfigError::TicketSourceAmbiguous),
                Some(RemoteLinkConfigError::PersonLink(
                    PersonLinkSettingError::UrlNotPersonLink
                )),
                Some(RemoteLinkConfigError::PersonLink(
                    PersonLinkSettingError::BearerNotJwt
                )),
            ]
        ),
        "{refused:?}"
    );
}

#[test]
fn an_unknown_field_is_refused() {
    let mut value = serde_json::to_value(config()).unwrap();
    value["peer"]["spki"] = "extra".into();

    let refused = parse_remote_link_config(&value.to_string());

    assert!(matches!(refused, Err(RemoteLinkConfigError::Malformed(_))));
}

#[test]
fn a_relative_socket_or_config_path_is_refused() {
    let mut relative = config();
    relative.socket = "gateway.sock".into();

    let socket = parse_remote_link_config(&text(&relative));
    let path = read_remote_link_config(Path::new("gateway.json"));

    assert!(matches!(
        socket,
        Err(RemoteLinkConfigError::SocketNotAbsolute)
    ));
    assert!(matches!(
        path,
        Err(RemoteLinkConfigError::ConfigPathNotAbsolute)
    ));
}

#[test]
fn a_peer_record_that_is_not_a_daemon_identity_is_refused() {
    // Arrange: a key one byte short, and a v4 machine id in the record.
    let mut short = config();
    short.peer.as_mut().unwrap().public_key_base64 =
        base64::engine::general_purpose::STANDARD.encode([9_u8; 1951]);
    let mut v4_machine = config();
    v4_machine.peer.as_mut().unwrap().machine_id =
        Uuid::from_bytes([0x11, 0, 0, 0, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0, 0]);

    // Act
    let short = parse_remote_link_config(&text(&short));
    let v4_machine = parse_remote_link_config(&text(&v4_machine));

    // Assert
    assert!(matches!(
        short,
        Err(RemoteLinkConfigError::PeerRecord(
            MalformedPeerIdentity::PublicKeyLength { len: 1951 }
        ))
    ));
    assert!(matches!(
        v4_machine,
        Err(RemoteLinkConfigError::PeerRecord(
            MalformedPeerIdentity::MachineId
        ))
    ));
}

#[test]
fn an_endpoint_no_target_could_name_is_refused_at_startup() {
    // Arrange: an empty endpoint id, an endpoint id that does not start with a lowercase
    // letter, and a service id that is not a canonical lowercase UUID.
    let mut empty_endpoint = config();
    empty_endpoint.endpoint.endpoint_id = String::new();
    let mut uppercase_endpoint = config();
    uppercase_endpoint.endpoint.endpoint_id = "Far-Mac".to_owned();
    let mut bad_service = config();
    bad_service.endpoint.service_id = "not-a-uuid".to_owned();

    // Act
    let refused = [empty_endpoint, uppercase_endpoint, bad_service]
        .map(|config| parse_remote_link_config(&text(&config)));

    // Assert
    for outcome in refused {
        assert!(
            matches!(outcome, Err(RemoteLinkConfigError::EndpointInvalid)),
            "{:?}",
            outcome.err()
        );
    }
}

#[test]
fn an_empty_ticket_is_refused() {
    let mut empty = config();
    empty.workspace_ticket = Some(WorkspaceTicketText(String::new()));

    let refused = parse_remote_link_config(&text(&empty));

    assert!(matches!(refused, Err(RemoteLinkConfigError::TicketSize)));
}

#[test]
fn staged_machine_routes_and_exact_peer_pin_are_checked_together() {
    let mut input = config();
    input.extra_endpoints.push("antigravity-local".into());
    input
        .session_endpoints
        .insert("s-forty".into(), "antigravity-local".into());
    input.staged_peer_policy = Some(StagedPeerPolicy {
        identifier: "dev.shravansunder.test.agstui-relay".into(),
        allowed_cdhash_hex: "ab".repeat(20),
    });
    let launch = parse_remote_link_config(&text(&input)).unwrap();
    assert_eq!(
        launch.sessions.readable_sessions()[0]
            .0
            .endpoint
            .endpoint_id,
        "antigravity-local"
    );
    assert_eq!(launch.routes.endpoint_for("unknown"), None);
    assert!(
        matches!(launch.peer_auth,GatewayPeerAuth::StagedPin { cdhash,.. } if cdhash==[0xab;20])
    );
    input.peer_auth = Some(StagedPeerAuth::StagedUidOnly);
    assert!(matches!(
        parse_remote_link_config(&text(&input)),
        Err(RemoteLinkConfigError::InvalidPeerPolicy)
    ));
    input.peer_auth = None;
    input
        .staged_peer_policy
        .as_mut()
        .unwrap()
        .allowed_cdhash_hex
        .pop();
    assert!(matches!(
        parse_remote_link_config(&text(&input)),
        Err(RemoteLinkConfigError::InvalidPeerPolicy)
    ));
    input.staged_peer_policy = None;
    input.extra_endpoints.clear();
    assert!(matches!(
        parse_remote_link_config(&text(&input)),
        Err(RemoteLinkConfigError::EndpointInvalid)
    ));
}
