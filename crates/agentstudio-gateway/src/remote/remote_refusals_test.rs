use super::*;

#[cfg(not(feature = "staged-peer-pin"))]
#[test]
fn default_refuses_peer_before_decoding_it() {
    assert!(matches!(
        parse_remote_link_config(r#"{"peer":{"not":"a pin"}}"#),
        Err(RemoteLinkConfigError::StagedFeatureRequired { field: "peer" })
    ));
}
#[cfg(feature = "staged-peer-pin")]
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
