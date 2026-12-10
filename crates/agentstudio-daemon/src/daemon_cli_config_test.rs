//! The daemon's config is parsed where it enters: a whole config maps field for field onto
//! the authority the daemon checks reads against, and each way a config is wrong is refused
//! before the daemon starts.

use super::*;

/// A UUIDv7 from `tag` and `index` (synthetic fixture ids).
fn v7(tag: u8, index: u8) -> Uuid {
    let mut bytes = [tag; 16];
    bytes[0] = index;
    bytes[6] = 0x70 | (tag & 0x0f);
    bytes[8] = 0x80 | (tag & 0x3f);
    Uuid::from_bytes(bytes)
}

fn one_key() -> String {
    base64::engine::general_purpose::STANDARD.encode([7_u8; 1952])
}

fn config() -> DaemonCliConfig {
    DaemonCliConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        router: "127.0.0.1:4100".parse().unwrap(),
        machine_id: v7(0x41, 0),
        organization_id: v7(0x31, 0),
        serving_generation: 3,
        cert_pem_path: "/private/daemon.crt".into(),
        key_pem_path: "/private/daemon.key".into(),
        key_set_generation: 9,
        verifying_keys: vec![VerifyingKeyConfig {
            kid: v7(0x61, 0),
            public_key_base64: one_key(),
        }],
        authority_fence: AuthorityFenceConfig {
            feed_epoch: Some(v7(0x71, 0)),
            organization_revision: Some(4),
            person_revisions: BTreeMap::from([(v7(0x21, 0), 5)]),
            workspace_auth_epochs: vec![WorkspaceAuthEpochConfig {
                person_id: v7(0x21, 0),
                workspace_id: v7(0x55, 0),
                epoch: 6,
            }],
            allowance_generations: BTreeMap::from([(v7(0x55, 0), 7)]),
            removed_kids: vec![v7(0x61, 1)],
            daemon_identity_generation: 3,
        },
        sessions: BTreeMap::from([("s-forty".to_owned(), v7(0x55, 0))]),
        utc_origin_unix_ms: Some(1_796_691_000_000),
    }
}

fn text(config: &DaemonCliConfig) -> String {
    serde_json::to_string(config).unwrap()
}

#[test]
fn a_whole_config_maps_field_for_field_onto_the_daemons_authority() {
    // Act
    let launch = parse_daemon_config(&text(&config())).unwrap();

    // Assert: every fence floor where the daemon's checks read it (the literals above).
    let person = PersonId::from_bytes(*v7(0x21, 0).as_bytes()).unwrap();
    let workspace = WorkspaceId::from_bytes(*v7(0x55, 0).as_bytes()).unwrap();
    let fence = &launch.reloadable.fence;
    assert_eq!(
        fence.feed_epoch.map(AuthorityFeedEpoch::id),
        Some(v7(0x71, 0))
    );
    assert_eq!(fence.organization_revision, Some(4));
    assert_eq!(fence.person_revisions.get(&person), Some(&5));
    assert_eq!(
        fence.workspace_auth_epochs.get(&(person, workspace)),
        Some(&6)
    );
    assert_eq!(fence.allowance_generations.get(&workspace), Some(&7));
    assert_eq!(
        fence.removed_kids.iter().copied().collect::<Vec<_>>(),
        vec![TicketKeyId::from_bytes(*v7(0x61, 1).as_bytes()).unwrap()]
    );
    assert_eq!(fence.daemon_identity_generation, 3);
    assert_eq!(launch.key_set.generation(), 9);
    assert_eq!(launch.key_set.len(), 1);
    assert_eq!(launch.machine_text(), v7(0x41, 0).hyphenated().to_string());
    assert_eq!(launch.serving_generation, 3);
    assert_eq!(launch.utc_origin_unix_ms, Some(1_796_691_000_000));
    let session = agentstudio_link_wire::SessionRef {
        session_id: "s-forty".to_owned(),
        history: 1,
    };
    use crate::session_workspace_directory::SessionWorkspaceDirectory as _;
    assert_eq!(
        launch.reloadable.sessions.workspace_of(&session),
        Some(workspace)
    );
}

#[test]
fn an_unknown_field_is_refused() {
    // Arrange: a field the daemon does not read, say a misspelt one.
    let mut value = serde_json::to_value(config()).unwrap();
    value["authority_fence"]["organisation_revision"] = 4.into();

    // Act
    let refused = parse_daemon_config(&value.to_string());

    // Assert
    assert!(
        matches!(refused, Err(DaemonConfigError::Malformed(_))),
        "{refused:?}"
    );
}

#[test]
fn a_relative_identity_path_is_refused() {
    let mut relative = config();
    relative.key_pem_path = "daemon.key".into();

    let refused = parse_daemon_config(&text(&relative));

    assert!(matches!(
        refused,
        Err(DaemonConfigError::PathNotAbsolute {
            field: "key_pem_path"
        })
    ));
}

#[test]
fn an_id_that_is_not_a_uuid_v7_is_refused() {
    // Arrange: a UUIDv4 machine id, and a v4 person in the fences.
    let v4 = Uuid::from_bytes([0x11, 0, 0, 0, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0, 0]);
    let mut machine = config();
    machine.machine_id = v4;
    let mut person = config();
    person.authority_fence.person_revisions = BTreeMap::from([(v4, 1)]);

    // Act
    let machine = parse_daemon_config(&text(&machine));
    let person = parse_daemon_config(&text(&person));

    // Assert
    assert!(matches!(
        machine,
        Err(DaemonConfigError::NotUuidV7 {
            field: "machine_id"
        })
    ));
    assert!(matches!(person, Err(DaemonConfigError::NotUuidV7 { .. })));
}

#[test]
fn a_verifying_key_that_is_not_an_ml_dsa_65_key_is_refused() {
    // Arrange: one key too short, one not base64 at all.
    let mut short = config();
    short.verifying_keys[0].public_key_base64 =
        base64::engine::general_purpose::STANDARD.encode([7_u8; 1951]);
    let mut garbled = config();
    garbled.verifying_keys[0].public_key_base64 = "not base64!".to_owned();

    // Act
    let short = parse_daemon_config(&text(&short));
    let garbled = parse_daemon_config(&text(&garbled));

    // Assert
    assert!(matches!(
        short,
        Err(DaemonConfigError::KeySet(
            TicketKeySetError::InvalidPublicKeyLength { actual: 1951, .. }
        ))
    ));
    assert!(matches!(
        garbled,
        Err(DaemonConfigError::KeyNotBase64 { .. })
    ));
}

#[test]
fn a_relative_config_path_is_refused_before_it_is_read() {
    let refused = read_daemon_config(Path::new("daemon.json"));

    assert!(matches!(
        refused,
        Err(DaemonConfigError::ConfigPathNotAbsolute)
    ));
}
