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
        socket: "/private/gateway/gateway.sock".into(),
        endpoint: RemoteEndpointConfig {
            service_id: "01900000-0000-7000-8000-000000000050".to_owned(),
            endpoint_id: "far-mac-0051".to_owned(),
        },
        machine_id: v7(0x41),
        peer: PeerRecordConfig {
            address: "127.0.0.1:4433".parse().unwrap(),
            public_key_base64: base64::engine::general_purpose::STANDARD.encode([9_u8; 1952]),
            identity_key_id: v7(0x51),
            generation: 2,
            machine_id: v7(0x41),
            organization_id: v7(0x31),
            not_after_unix_ms: 1_796_694_600_000,
        },
        workspace_ticket: WorkspaceTicketText(TICKET.to_owned()),
        central_session_list: Some("127.0.0.1:4200".parse().unwrap()),
        sessions: BTreeMap::from([("s-forty".to_owned(), 3)]),
        utc_origin_unix_ms: None,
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
    assert_eq!(launch.peer.address, "127.0.0.1:4433".parse().unwrap());
    assert_eq!(launch.peer.public_key, vec![9_u8; 1952]);
    assert_eq!(launch.peer.generation, 2);
    assert_eq!(launch.peer.not_after_unix_ms, 1_796_694_600_000);
    assert_eq!(launch.machine_id.as_bytes(), v7(0x41).as_bytes());
    assert_eq!(launch.ticket.as_bytes(), TICKET.as_bytes());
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
    short.peer.public_key_base64 = base64::engine::general_purpose::STANDARD.encode([9_u8; 1951]);
    let mut v4_machine = config();
    v4_machine.peer.machine_id =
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
    empty.workspace_ticket = WorkspaceTicketText(String::new());

    let refused = parse_remote_link_config(&text(&empty));

    assert!(matches!(refused, Err(RemoteLinkConfigError::TicketSize)));
}
