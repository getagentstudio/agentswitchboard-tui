use super::*;

#[cfg(not(feature = "staged-peer-pin"))]
#[test]
fn default_refuses_peer_before_decoding_it() {
    assert!(matches!(
        parse_remote_link_config(r#"{"peer":{"not":"a pin"}}"#),
        Err(RemoteLinkConfigError::StagedFeatureRequired { field: "peer" })
    ));
}
#[cfg(all(feature = "staged-peer-pin", not(feature = "staged-authority")))]
#[test]
fn peer_only_does_not_enable_authority() {
    let mut config = serde_json::json!({"socket":"/private/gateway.sock","endpoint":{"service_id":"service","endpoint_id":"endpoint"},"machine_id":Uuid::nil(),"peer":{"address":"127.0.0.1:0","public_key_base64":"","identity_key_id":Uuid::nil(),"generation":1,"machine_id":Uuid::nil(),"organization_id":Uuid::nil(),"not_after_unix_ms":1}});
    for (key, value) in [
        ("workspace_ticket", serde_json::json!("text")),
        ("sessions", serde_json::json!({"s":1})),
        ("central_session_list", serde_json::json!("127.0.0.1:0")),
    ] {
        config[key] = value;
        assert!(
            matches!(parse_remote_link_config(&config.to_string()),Err(RemoteLinkConfigError::StagedFeatureRequired{field}) if field==key)
        );
        config.as_object_mut().unwrap().remove(key);
    }
}

fn broker_config() -> serde_json::Value {
    let id = "01900000-0000-7000-8000-000000000050";
    serde_json::json!({
        "socket":"/private/gateway.sock", "endpoint":{"service_id":id,"endpoint_id":"codex-local"},
        "machine_id":id, "router_broker":{"person_id":id},
        "central_person_link":{"url":format!("wss://central.example/v1/organizations/{id}/ws/cli"),"workspace_ids":[id]}
    })
}

#[test]
fn broker_clock_override_requires_debug_or_staging() {
    let mut input = broker_config();
    input["utc_origin_unix_ms"] = 1.into();
    let result = parse_remote_link_config(&input.to_string());
    if cfg!(any(
        debug_assertions,
        feature = "staged-authority",
        feature = "staged-peer-pin"
    )) {
        assert_eq!(result.unwrap().utc_origin_unix_ms, Some(1));
    } else {
        assert!(matches!(
            result,
            Err(RemoteLinkConfigError::StagedFeatureRequired {
                field: "utc_origin_unix_ms"
            })
        ));
    }
}

#[test]
fn broker_launch_requires_a_person_link_without_file_credentials_or_static_authority() {
    let value = broker_config();
    let id = "01900000-0000-7000-8000-000000000050";
    let parse = |input: &serde_json::Value| parse_remote_link_config(&input.to_string());
    let launch = parse(&value).unwrap();
    assert_eq!(launch.central_machine_id().unwrap().as_str(), id);
    let GatewayLinkMode::RouterBroker {
        url,
        broker,
        workspace_ids,
    } = launch.mode
    else {
        panic!("missing broker ticket source")
    };
    assert_eq!(broker.person_id.to_string(), id);
    assert_eq!(url.organization().as_str(), id);
    assert_eq!(workspace_ids.unwrap()[0].to_string(), id);
    let mut input = value.clone();
    input["router_broker"]["router_root"] = "/tmp/debug".into();
    assert_eq!(parse(&input).is_ok(), cfg!(debug_assertions));
    input["router_broker"]["router_root"] = "relative".into();
    assert!(parse(&input).is_err());
    for field in ["bearer_token", "bearer_file"] {
        let mut input = value.clone();
        input["central_person_link"][field] = "/private/token".into();
        assert!(matches!(
            parse(&input),
            Err(RemoteLinkConfigError::InvalidBearerSource)
        ));
    }
    for (field, entry) in [
        ("workspace_ticket", "ticket".into()),
        ("sessions", serde_json::json!({"s": 1})),
        ("central_session_list", "127.0.0.1:1".into()),
        ("central_person_link", serde_json::Value::Null),
    ] {
        let mut input = value.clone();
        input[field] = entry;
        assert!(matches!(
            parse(&input),
            Err(RemoteLinkConfigError::TicketSourceAmbiguous)
        ));
    }
    let mut input = value.clone();
    input["router_broker"]["person_id"] = Uuid::nil().to_string().into();
    assert!(matches!(
        parse(&input),
        Err(RemoteLinkConfigError::NotUuidV7 {
            field: "router_broker.person_id"
        })
    ));
    input = value.clone();
    input["central_person_link"]["workspace_ids"][0] = Uuid::nil().to_string().into();
    assert!(matches!(
        parse(&input),
        Err(RemoteLinkConfigError::NotUuidV7 {
            field: "central_person_link.workspace_ids"
        })
    ));
    input = value.clone();
    input["central_person_link"]["url"] =
        format!("ws://central.example/v1/organizations/{id}/ws/cli").into();
    assert!(parse(&input).is_err());
    input = value.clone();
    input["router_broker"] = serde_json::Value::Null;
    assert!(matches!(
        parse(&input),
        Err(RemoteLinkConfigError::PeerSourceAmbiguous)
    ));
    input = value;
    input["peer"] = serde_json::json!({"address":"127.0.0.1:1","public_key_base64":"","identity_key_id":id,"generation":1,"machine_id":id,"organization_id":id,"not_after_unix_ms":1});
    assert!(matches!(
        parse(&input),
        Err(RemoteLinkConfigError::PeerSourceAmbiguous)
    ));
    #[cfg(not(feature = "staged-peer-pin"))]
    {
        input["router_broker"] = serde_json::Value::Null;
        assert!(matches!(
            parse(&input),
            Err(RemoteLinkConfigError::StagedFeatureRequired { field: "peer" })
        ));
    }
}
