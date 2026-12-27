use super::*;
use crate::{
    opencode_transport::tests::{open, send, setup_with_backend},
    route_backend::Backend,
};
use agentstudio_gateway_contract::session_commands_ext_wire::client::SessionCapabilities;
use serde_json::{Value, json};
fn driver() -> Backend {
    let mut backend = Backend::default();
    let caps:SessionCapabilities=serde_json::from_value(json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo","current":{"model":"a","mode":"code"},"models":[{"id":"a","name":"A","efforts":["high"]}],"modes":[{"id":"code","name":"Code"},{"id":"plan","name":"Plan"}],"skills":[],"commands":[],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})).unwrap();
    backend.catalog = Some(caps);
    backend
}
#[tokio::test]
async fn repeated_choices_cost_no_call_and_a_mode_and_effort_change_cost_one() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    let select = |mode: &str| json!({"agent":format!("claude/{mode}")});
    let model = json!({"model":{"providerID":"claude","id":"a"}});
    for (path, input) in [
        ("session/ses_demo/agent", select("code")),
        ("session/ses_demo/model", model),
    ] {
        assert_eq!(send(&t, path, Some(input)).await.status, 204);
    }
    assert!(backend.tools.lock().unwrap().is_empty());
    assert_eq!(
        send(&t, "session/ses_demo/agent", Some(select("plan")))
            .await
            .status,
        204
    );
    let model = json!({"model":{"providerID":"claude","id":"a","variant":"high"}});
    assert_eq!(
        send(&t, "session/ses_demo/model", Some(model)).await.status,
        204
    );
    let calls = backend.tools.lock().unwrap();
    assert!(
        matches!(calls.as_slice(),[ClientTool::SessionSettingsChange{mode:Some(m),effort:Some(e),model:None,..}] if m=="plan"&&e=="high")
    );
    assert!(backend.commands.lock().unwrap().is_empty());
}
#[tokio::test]
async fn creation_reuses_only_the_same_unsettled_operation() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    t.show_home();
    for (alias, mode) in [
        ("alias-one", "code"),
        ("alias-two", "code"),
        ("alias-three", "plan"),
    ] {
        let body = json!({"id":alias,"agent":format!("claude/{mode}"),"model":{"providerID":"claude","id":"a"}});
        let response = send(&t, "session", Some(body)).await;
        assert_eq!(response.status, 400);
        let message: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(
            message["message"],
            "The session may have been started. Press Enter to ask again."
        );
    }
    let starts = backend.starts.lock().unwrap();
    assert_eq!(starts.len(), 3);
    assert_eq!(starts[0].operation_id, starts[1].operation_id);
    assert_ne!(starts[1].operation_id, starts[2].operation_id);
    assert_eq!(starts[0].working_directory, "/demo");
}

#[tokio::test]
async fn accepting_the_first_prompt_announces_the_real_session_before_deleting_the_alias() {
    let (t, backend) = setup_with_backend(Backend {
        create_child: true,
        ..driver()
    });
    open(&t).await;
    t.show_home();
    let alias = "ses_local";
    let start = send(
        &t,
        "session",
        Some(json!({"id":alias,"agent":"claude/code","model":{"providerID":"claude","id":"a"}})),
    )
    .await;
    assert_eq!(start.status, 200);
    let session: Value = serde_json::from_slice(&start.bytes().await.unwrap()).unwrap();
    assert_eq!(session["data"]["id"], alias);
    assert_eq!(t.real_id(alias).as_deref(), Some("ses_1"));
    let mut events = t.events.subscribe();
    let first = send(
        &t,
        "session/ses_local/prompt",
        Some(json!({"text":"first"})),
    )
    .await;
    assert_eq!(first.status, 200);
    assert_eq!(
        backend.commands.lock().unwrap()[0].target.session_id,
        "ses_1"
    );
    let next = |rx: &mut tokio::sync::broadcast::Receiver<bytes::Bytes>| {
        let frame = rx.try_recv().unwrap();
        let text = std::str::from_utf8(&frame)
            .unwrap()
            .trim()
            .strip_prefix("data: ")
            .unwrap();
        serde_json::from_str::<Value>(text).unwrap()
    };
    let created = next(&mut events);
    assert_eq!(created["type"], "session.created");
    assert_eq!(created["data"]["sessionID"], "ses_1");
    assert_eq!(next(&mut events)["type"], "switchboard.start.ready");
    assert!(events.try_recv().is_err());
    t.complete_navigation("ses_1");
    let removed = next(&mut events);
    assert_eq!(removed["type"], "session.deleted");
    assert_eq!(removed["data"]["sessionID"], alias);
}

fn empty_mac(local: bool, multiple: bool) -> Backend {
    let mut workspaces = vec![json!({"workspaceId":"01938a3e-7c2d-7a11-8b22-334455667741"})];
    if multiple {
        workspaces.push(json!({"workspaceId":"01938a3e-7c2d-7a11-8b22-334455667742"}));
    }
    Backend {
        directory: Some(serde_json::from_value(json!({
            "sessions":[], "workspaces":workspaces,
            "machines":[{"machineId":"m","thisMac":local,"reachable":true,
            "endpoints":[{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}]}]
        })).unwrap()),
        ..driver()
    }
}
fn first_start() -> Value {
    json!({"id":"ses_local","agent":"claude/code","model":{"providerID":"claude","id":"a"}})
}
#[tokio::test]
async fn empty_machine_uses_launch_directory_only_on_this_mac() {
    for (local, expected) in [(true, "/launched"), (false, "/demo")] {
        let (t, backend) = setup_with_backend(empty_mac(local, false));
        let t = t.with_launch_directory(Some("/launched".into()));
        assert_eq!(send(&t, "session", None).await.status, 200);
        assert!(!t.needs_workspace());
        send(&t, "session", Some(first_start())).await;
        let starts = backend.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].working_directory, expected);
    }
}
#[tokio::test]
async fn selecting_a_workspace_without_a_folder_does_not_commit_a_start() {
    let (t, backend) = setup_with_backend(empty_mac(true, true));
    assert_eq!(send(&t, "session", None).await.status, 200);
    assert!(t.needs_workspace());
    let workspace = "01938a3e-7c2d-7a11-8b22-334455667742";
    let path = "switchboard/folder";
    assert_eq!(
        send(&t, path, Some(json!({"workspace":workspace})))
            .await
            .status,
        200
    );
    assert!(t.needs_workspace());
    assert!(backend.starts.lock().unwrap().is_empty());
    assert_eq!(
        send(
            &t,
            path,
            Some(json!({"workspace":workspace,"folder":"/chosen"}))
        )
        .await
        .status,
        200
    );
    assert!(!t.needs_workspace());
    send(&t, "session", Some(first_start())).await;
    let starts = backend.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].working_directory, "/chosen");
    assert_eq!(starts[0].workspace_id.as_deref(), Some(workspace));
}
#[tokio::test]
async fn a_closed_relay_disables_retry_and_refuses_prompt_delivery() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    let target = t.lock().attachment.as_ref().unwrap().target.clone();
    t.relay_closed();
    assert!(t.relay_is_closed());
    assert!(t.lost_at_ms().is_some());
    assert!(!t.retry_lost(&target));
    assert_eq!(
        send(&t, "session/ses_demo/prompt", Some(json!({"text":"draft"})))
            .await
            .status,
        400
    );
    assert!(backend.commands.lock().unwrap().is_empty());
    assert_eq!(
        agstui_projection::router_reason_words::relay_lost(52_320_000),
        "Connection lost at 14:32. What you see is from then. Close this window and open it again."
    );
}
