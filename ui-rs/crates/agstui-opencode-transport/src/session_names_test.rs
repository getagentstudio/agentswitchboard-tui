use crate::opencode_transport::tests::{get, open, send, setup_with_backend};
use crate::session_settings::tests::driver;
use serde_json::json;

#[tokio::test]
async fn the_first_prompt_replaces_the_folder_and_survives_empty_directory_replies() {
    let mut peer = driver();
    peer.directory=Some(serde_json::from_value(json!({"sessions":[{"sessionId":"ses_demo","machineId":"m","title":"","endpoint":{"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"}}],"partial":true})).unwrap());
    let (t, backend) = setup_with_backend(peer);
    open(&t).await;
    assert_eq!(
        get(&t, "session/ses_demo").await["data"]["title"],
        "demo · Claude"
    );
    backend
        .newest_order
        .store(4, std::sync::atomic::Ordering::SeqCst);
    get(&t, "session/ses_demo/message").await;
    assert_eq!(
        get(&t, "session/ses_demo").await["data"]["title"],
        "demo · Claude",
        "a tail is not the first page"
    );
    get(&t, "session/ses_demo/message?limit=60&order=asc").await;
    t.detach();
    assert_eq!(get(&t, "session").await["data"][0]["title"], "row");
}

#[tokio::test]
async fn created_session_uses_only_its_first_accepted_prompt() {
    let mut peer = driver();
    peer.create_child = true;
    peer.directory=Some(serde_json::from_value(json!({"sessions":(["ses_demo","ses_1"]).map(|id|json!({"sessionId":id,"machineId":"m","workspaceId":"01938a3e-7c2d-7a11-8b22-334455667741","title":"","endpoint":{"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"}})),"partial":true})).unwrap());
    let (t, _) = setup_with_backend(peer);
    open(&t).await;
    t.show_home();
    let start=send(&t,"session",Some(json!({"id":"ses_local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}}))).await;
    assert_eq!(start.status, 200);
    for text in ["\n  \nGarden \u{202e}plans\nline two", "Later"] {
        assert_eq!(
            send(&t, "session/ses_local/prompt", Some(json!({"text":text})))
                .await
                .status,
            200
        );
    }
    t.complete_navigation("ses_1");
    assert_eq!(get(&t, "session").await["data"][1]["title"], "Garden plans");
}
