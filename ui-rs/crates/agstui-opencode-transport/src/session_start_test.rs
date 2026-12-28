use super::*;

#[tokio::test]
async fn starting_codex_is_distinct_from_opening_an_existing_chat() {
    let (transport, backend) = crate::opencode_transport::tests::setup();
    let input = serde_json::from_value(
        json!({"id":"local","agent":"Codex · Auto","model":{"providerID":"codex","id":"default"}}),
    )
    .unwrap();
    let options = serde_json::from_value(json!({
        "agents":[{"agentProgram":"codex","endpoint":{"serviceId":"00000000-0000-4000-8000-000000000001","endpointId":"codex-local"},"modes":[],"models":[],"catalogue":"none"}],
        "folders":["/demo"],"foldersTruncated":false
    })).unwrap();
    let response = transport
        .start_request(&input, "m".into(), "w".into(), None, &options)
        .unwrap_err();
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body["message"],
        "Codex sessions can't be started from here yet."
    );
    assert!(backend.starts.lock().unwrap().is_empty());
}
