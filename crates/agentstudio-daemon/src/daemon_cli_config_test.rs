//! The daemon's config is parsed where it enters: a whole config maps field for field onto
//! the authority the daemon checks reads against, and each way a config is wrong is refused
//! before the daemon starts.

use super::*;
#[cfg(not(feature = "staged-authority"))]
use base64::Engine as _;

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
        router: Some("127.0.0.1:4100".parse().unwrap()),
        router_broker: None,
        machine_id: v7(0x41, 0),
        organization_id: v7(0x31, 0),
        serving_generation: 3,
        cert_pem_path: None,
        key_pem_path: None,
        peer_public_key_out: None,
        central_authority_link: None,
        central_person_authority_link: None,
        key_set_generation: Some(9),
        verifying_keys: Some(vec![VerifyingKeyConfig {
            kid: v7(0x61, 0),
            public_key_base64: one_key(),
        }]),
        authority_fence: Some(AuthorityFenceConfig {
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
        }),
        session_log_path: None,
        sessions: BTreeMap::from([("s-forty".to_owned(), v7(0x55, 0))]),
        utc_origin_unix_ms: Some(1_796_691_000_000),
    }
}

/// The same daemon reading Central's live feed instead of the file's keys and fences.
fn central_link_config() -> DaemonCliConfig {
    DaemonCliConfig {
        central_authority_link: Some(CentralMachineLinkConfig {
            url: format!(
                "wss://central.example/v1/organizations/{}/link",
                v7(0x31, 0)
            ),
            machine_token: MachineTokenText("machine.token-1".to_owned()),
        }),
        key_set_generation: None,
        verifying_keys: None,
        authority_fence: None,
        sessions: BTreeMap::new(),
        ..config()
    }
}

/// The file's static authority, or the case fails.
#[cfg(feature = "staged-authority")]
fn static_authority(launch: &DaemonLaunch) -> (&ValidatedTicketKeySet, &AuthorityFenceState) {
    match &direct(launch).authority {
        DaemonAuthoritySource::ConfigFile { key_set, fence } => (key_set, fence),
        DaemonAuthoritySource::CentralMachineLink(_)
        | DaemonAuthoritySource::CentralPersonAuthorityLink(_) => {
            panic!("not the file's authority")
        }
    }
}

#[cfg(feature = "staged-authority")]
fn direct(launch: &DaemonLaunch) -> &DirectDaemonSettings {
    let DaemonLaunchMode::Direct(settings) = &launch.mode else {
        panic!("expected direct launch")
    };
    settings
}

fn text(config: &DaemonCliConfig) -> String {
    serde_json::to_string(config).unwrap()
}

#[cfg(feature = "staged-authority")]
#[test]
fn a_whole_config_maps_field_for_field_onto_the_daemons_authority() {
    // Act
    let launch = parse_daemon_config(&text(&config())).unwrap();

    // Assert: every fence floor where the daemon's checks read it (the literals above).
    let person = PersonId::from_bytes(*v7(0x21, 0).as_bytes()).unwrap();
    let workspace = WorkspaceId::from_bytes(*v7(0x55, 0).as_bytes()).unwrap();
    let (key_set, fence) = static_authority(&launch);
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
    assert_eq!(key_set.generation(), 9);
    assert_eq!(key_set.len(), 1);
    assert_eq!(launch.machine_text(), v7(0x41, 0).hyphenated().to_string());
    assert_eq!(direct(&launch).serving_generation, 3);
    assert_eq!(launch.utc_origin_unix_ms, Some(1_796_691_000_000));
    let session = agentstudio_link_wire::SessionRef {
        session_id: "s-forty".to_owned(),
        history: 1,
    };
    use crate::session_workspace_directory::SessionWorkspaceDirectory as _;
    let DaemonSessionWorkspaceSource::ConfigSessions(table) = &direct(&launch).session_workspaces
    else {
        panic!("expected the config's session table");
    };
    assert_eq!(table.workspace_of(&session), Some(workspace));
}

#[cfg(feature = "staged-authority")]
#[test]
fn a_central_link_config_starts_the_daemon_fenced_and_names_its_link() {
    // Act
    let launch = parse_daemon_config(&text(&central_link_config())).unwrap();
    let (key_set, fence) = launch.starting_authority().unwrap();

    // Assert: nothing admits until the feed is whole; the link is the config's, for this
    // machine; the token prints only as its length.
    assert!(key_set.is_empty());
    assert_eq!(fence.feed_epoch, None);
    assert_eq!(fence.daemon_identity_generation, 3);
    let DaemonAuthoritySource::CentralMachineLink(settings) = &direct(&launch).authority else {
        panic!("not Central's link");
    };
    assert_eq!(
        settings.url.as_str(),
        format!(
            "wss://central.example/v1/organizations/{}/link",
            v7(0x31, 0)
        )
    );
    assert_eq!(settings.machine_token.expose(), "machine.token-1");
    assert_eq!(
        settings.target_machine_id.as_str(),
        v7(0x41, 0).hyphenated().to_string()
    );
    let printed = format!("{launch:?} {:?}", central_link_config());
    assert!(!printed.contains("machine.token-1"), "{printed}");
}

#[cfg(feature = "staged-authority")]
#[test]
fn both_authority_sources_or_neither_or_a_wrong_link_is_refused() {
    // Arrange
    let both = DaemonCliConfig {
        central_authority_link: central_link_config().central_authority_link,
        ..config()
    };
    let neither = DaemonCliConfig {
        central_authority_link: None,
        ..central_link_config()
    };
    let half_static = DaemonCliConfig {
        authority_fence: None,
        ..config()
    };
    let mut person_link_url = central_link_config();
    if let Some(link) = person_link_url.central_authority_link.as_mut() {
        link.url = format!(
            "wss://central.example/v1/organizations/{}/ws/cli",
            v7(0x31, 0)
        );
    }
    let mut spaced_token = central_link_config();
    if let Some(link) = spaced_token.central_authority_link.as_mut() {
        link.machine_token = MachineTokenText("two words".to_owned());
    }

    // Act
    let refused: Vec<_> = [both, neither, half_static, person_link_url, spaced_token]
        .iter()
        .map(|config| parse_daemon_config(&text(config)).err())
        .collect();

    // Assert
    assert!(
        matches!(
            refused.as_slice(),
            [
                Some(DaemonConfigError::AuthoritySourceAmbiguous),
                Some(DaemonConfigError::AuthoritySourceAmbiguous),
                Some(DaemonConfigError::AuthoritySourceAmbiguous),
                Some(DaemonConfigError::MachineLink(
                    MachineLinkSettingError::UrlNotMachineLink
                )),
                Some(DaemonConfigError::MachineLink(
                    MachineLinkSettingError::TokenNotBearer
                )),
            ]
        ),
        "{refused:?}"
    );
}

#[cfg(feature = "staged-authority")]
#[test]
fn session_log_accepts_an_omitted_table() {
    let mut value = serde_json::to_value(central_link_config()).unwrap();
    value.as_object_mut().unwrap().remove("sessions");
    value["session_log_path"] = "/router/session-log.sqlite".into();

    let launch = parse_daemon_config(&value.to_string()).unwrap();
    assert!(matches!(&direct(&launch).session_workspaces,
        DaemonSessionWorkspaceSource::SessionLog(path) if path == Path::new("/router/session-log.sqlite")));
}

#[cfg(feature = "staged-authority")]
#[test]
fn session_log_refuses_relative_paths_and_conflicting_tables() {
    let mut value = serde_json::to_value(config()).unwrap();
    value["session_log_path"] = "/router/session-log.sqlite".into();
    let ambiguous = parse_daemon_config(&value.to_string()).unwrap_err();
    assert!(matches!(
        ambiguous,
        DaemonConfigError::SessionWorkspaceSourceAmbiguous
    ));

    value["sessions"] = serde_json::json!({});
    value["session_log_path"] = "session-log.sqlite".into();
    assert!(matches!(
        parse_daemon_config(&value.to_string()),
        Err(DaemonConfigError::PathNotAbsolute {
            field: "session_log_path"
        })
    ));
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

#[cfg(feature = "staged-authority")]
#[test]
fn a_relative_identity_path_is_refused() {
    let mut relative = central_link_config();
    relative.peer_public_key_out = Some("daemon-peer.pub.json".into());

    let refused = parse_daemon_config(&text(&relative));

    assert!(matches!(
        refused,
        Err(DaemonConfigError::PathNotAbsolute {
            field: "peer_public_key_out"
        })
    ));
}

#[cfg(feature = "staged-authority")]
#[test]
fn an_id_that_is_not_a_uuid_v7_is_refused() {
    // Arrange: a UUIDv4 machine id, and a v4 person in the fences.
    let v4 = Uuid::from_bytes([0x11, 0, 0, 0, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 0, 0, 0]);
    let mut machine = config();
    machine.machine_id = v4;
    let mut person = config();
    if let Some(fence) = person.authority_fence.as_mut() {
        fence.person_revisions = BTreeMap::from([(v4, 1)]);
    }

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

#[cfg(feature = "staged-authority")]
#[test]
fn a_verifying_key_that_is_not_an_ml_dsa_65_key_is_refused() {
    // Arrange: one key too short, one not base64 at all.
    let with_key = |public_key_base64: String| DaemonCliConfig {
        verifying_keys: Some(vec![VerifyingKeyConfig {
            kid: v7(0x61, 0),
            public_key_base64,
        }]),
        ..config()
    };
    let short = with_key(base64::engine::general_purpose::STANDARD.encode([7_u8; 1951]));
    let garbled = with_key("not base64!".to_owned());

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

fn person_config() -> DaemonCliConfig {
    DaemonCliConfig {
        central_authority_link: None,
        central_person_authority_link: Some(CentralPersonAuthorityLinkConfig {
            url: format!(
                "wss://central.example/v1/organizations/{}/ws/cli",
                v7(0x31, 0)
            ),
            person_id: v7(0x21, 0).to_string(),
            bearer_file: None,
        }),
        ..central_link_config()
    }
}
#[cfg(feature = "staged-authority")]
#[test]
fn person_feed_starts_fenced_and_requires_exactly_one_source_and_a_canonical_scope() {
    let mut input = person_config();
    let launch = parse_daemon_config(&text(&input)).unwrap();
    let (keys, fence) = launch.starting_authority().unwrap();
    assert!(keys.is_empty());
    assert_eq!(fence.feed_epoch, None);
    let DaemonAuthoritySource::CentralPersonAuthorityLink(settings) = &direct(&launch).authority
    else {
        panic!()
    };
    assert_eq!(settings.person_id.as_bytes(), v7(0x21, 0).as_bytes());
    assert_eq!(
        settings.target_machine_id.as_str(),
        launch.machine_id.to_string()
    );
    input.central_authority_link = central_link_config().central_authority_link;
    assert!(matches!(
        parse_daemon_config(&text(&input)),
        Err(DaemonConfigError::AuthoritySourceAmbiguous)
    ));
    input.central_authority_link = None;
    input.organization_id = v7(0x31, 1);
    assert!(matches!(
        parse_daemon_config(&text(&input)),
        Err(DaemonConfigError::PersonLink(_))
    ));
    input = person_config();
    for id in [
        v7(0xab, 0).to_string().to_uppercase(),
        Uuid::nil().to_string(),
        v7(0x21, 0).simple().to_string(),
    ] {
        input
            .central_person_authority_link
            .as_mut()
            .unwrap()
            .person_id = id;
        assert!(matches!(
            parse_daemon_config(&text(&input)),
            Err(DaemonConfigError::NotUuidV7 { field: "person_id" })
        ));
    }
}

#[cfg(not(feature = "staged-authority"))]
#[test]
fn default_build_refuses_direct_router_with_any_authority() {
    for mut input in [config(), central_link_config(), person_config()] {
        input.utc_origin_unix_ms = None;
        assert!(matches!(
            parse_daemon_config(&text(&input)),
            Err(DaemonConfigError::StagedFeatureRequired { field: "router" })
        ));
    }
}

#[cfg(all(feature = "staged-authority", not(feature = "staged-bearer-file")))]
#[test]
fn staged_authority_alone_refuses_a_bearer_file() {
    let mut input = person_config();
    input
        .central_person_authority_link
        .as_mut()
        .unwrap()
        .bearer_file = Some("/fixture/token".into());
    assert!(matches!(
        parse_daemon_config(&text(&input)),
        Err(DaemonConfigError::StagedFeatureRequired {
            field: "central_person_authority_link.bearer_file"
        })
    ));
}

fn broker_config() -> serde_json::Value {
    serde_json::json!({
        "bind":"127.0.0.1:0", "machine_id":v7(0x41,0), "organization_id":v7(0x31,0),
        "router_broker":{}
    })
}

#[test]
fn broker_clock_override_requires_debug_or_staging() {
    let mut input = broker_config();
    input["utc_origin_unix_ms"] = 0.into();
    let result = parse_daemon_config(&input.to_string());
    if cfg!(any(debug_assertions, feature = "staged-authority")) {
        assert_eq!(result.unwrap().utc_origin_unix_ms, Some(0));
    } else {
        assert!(matches!(
            result,
            Err(DaemonConfigError::StagedFeatureRequired {
                field: "utc_origin_unix_ms"
            })
        ));
    }
}

#[test]
fn disk_identity_is_retired_even_for_absolute_paths() {
    for name in ["cert_pem_path", "key_pem_path"] {
        let mut input = broker_config();
        for path in ["daemon.key", "/private/daemon.key"] {
            input[name] = path.into();
            assert!(
                matches!(parse_daemon_config(&input.to_string()),Err(DaemonConfigError::DiskIdentityRetired{field}) if field==name)
            );
        }
    }
}

#[cfg(not(feature = "staged-authority"))]
#[test]
fn only_loopback_is_available_before_retry_validation() {
    let mut input = broker_config();
    for bind in ["0.0.0.0:9000", "192.168.1.10:9000", "[::]:9000"] {
        input["bind"] = bind.into();
        assert!(matches!(
            parse_daemon_config(&input.to_string()),
            Err(DaemonConfigError::NonLoopbackBindRefused)
        ));
    }
    input["bind"] = "[::1]:9000".into();
    assert!(parse_daemon_config(&input.to_string()).is_ok());
}

#[test]
fn broker_launch_starts_fenced_and_refuses_competing_sources() {
    let value = broker_config();
    let parse = |input: &serde_json::Value| parse_daemon_config(&input.to_string());
    let launch = parse(&value).unwrap();
    let (keys, fence) = launch.starting_authority().unwrap();
    assert!(keys.is_empty());
    assert_eq!(fence.feed_epoch, None);
    assert_eq!(fence.daemon_identity_generation, 0);
    for path in ["/private/daemon-peer.pub.json", "daemon-peer.pub.json"] {
        let mut input = value.clone();
        input["peer_public_key_out"] = path.into();
        assert!(
            matches!(
                parse(&input),
                Err(DaemonConfigError::BrokerPeerPublicKeyOutRefused)
            ),
            "{path}"
        );
    }
    let mut sources = serde_json::to_value(config()).unwrap();
    sources["central_authority_link"] =
        serde_json::to_value(central_link_config().central_authority_link).unwrap();
    sources["central_person_authority_link"] =
        serde_json::to_value(person_config().central_person_authority_link).unwrap();
    sources["session_log_path"] = "/private/log".into();
    for field in [
        "router",
        "central_authority_link",
        "central_person_authority_link",
        "key_set_generation",
        "verifying_keys",
        "authority_fence",
        "sessions",
        "session_log_path",
        "serving_generation",
    ] {
        let mut input = value.clone();
        input[field] = sources[field].clone();
        let expected = match field {
            "router" => DaemonConfigError::RouterSourceAmbiguous,
            "serving_generation" => DaemonConfigError::BrokerGenerationConflict,
            _ => DaemonConfigError::AuthoritySourceAmbiguous,
        };
        assert_eq!(
            std::mem::discriminant(&parse(&input).unwrap_err()),
            std::mem::discriminant(&expected),
            "{field}"
        );
    }
    let mut input = value.clone();
    input["router_broker"] = serde_json::Value::Null;
    assert!(matches!(
        parse(&input),
        Err(DaemonConfigError::RouterSourceAmbiguous)
    ));
    input = value.clone();
    input["bind"] = "0.0.0.0:0".into();
    assert!(matches!(
        parse(&input),
        Err(DaemonConfigError::NonLoopbackBindRefused)
    ));
    for field in ["machine_id", "organization_id"] {
        input = value.clone();
        input[field] = Uuid::nil().to_string().into();
        assert!(matches!(parse(&input), Err(DaemonConfigError::NotUuidV7{field:f}) if f==field));
    }
    input = value;
    input["router_broker"]["router_root"] = "/tmp/debug".into();
    assert_eq!(parse(&input).is_ok(), cfg!(debug_assertions));
    input["router_broker"]["router_root"] = "relative".into();
    assert!(parse(&input).is_err());
}
