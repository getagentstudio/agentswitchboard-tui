use super::*;
use crate::{
    opencode_transport::tests::{open, send, setup_with_backend},
    route_backend::Backend,
};
use agentstudio_gateway_contract::session_commands_ext_wire::client::SessionCapabilities;
use serde_json::{Value, json};
pub(crate) fn driver() -> Backend {
    let mut backend = Backend::default();
    let caps:SessionCapabilities=serde_json::from_value(json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo","current":{"model":"a","mode":"code"},"models":[{"id":"a","name":"A","efforts":["high"]}],"modes":[{"id":"code","name":"Code"},{"id":"plan","name":"Plan"}],"skills":[],"commands":[],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})).unwrap();
    backend.catalog = Some(caps);
    backend
}
#[tokio::test]
async fn repeated_choices_cost_no_call_and_a_mode_and_effort_change_cost_one() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    let select = |mode: &str| json!({"agent":format!("Claude · {mode}")});
    let model = json!({"model":{"providerID":"claude","id":"a"}});
    for (path, input) in [
        ("session/ses_demo/agent", select("Code")),
        ("session/ses_demo/model", model),
    ] {
        assert_eq!(send(&t, path, Some(input)).await.status, 204);
    }
    assert!(backend.tools.lock().unwrap().is_empty());
    t.pick_mode("ses_demo", "Claude · Plan");
    assert_eq!(
        send(&t, "session/ses_demo/agent", Some(select("Plan")))
            .await
            .status,
        204
    );
    for variant in [None, Some("high")] {
        if variant.is_some() {
            t.pick_effort(Some("ses_demo"), "claude", variant);
        }
        assert_eq!(
            t.draft_variant(
                "ses_demo",
                "claude",
                "a",
                "Claude · Plan",
                &["high".into()],
                variant
            )
            .as_deref(),
            variant
        );
    }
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
async fn home_forgets_a_failed_tab_without_abandoning_the_operation() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    t.show_home();
    for alias in ["first-alias", "second-alias"] {
        let body =
            json!({"id":alias,"agent":"Claude · Code","model":{"providerID":"claude","id":"a"}});
        assert_eq!(send(&t, "session", Some(body)).await.status, 400);
        assert!(t.failed_start(alias));
        t.show_home();
        assert!(!t.failed_start(alias));
        assert!(t.has_home_retry());
    }
    let starts = backend.starts.lock().unwrap();
    assert_eq!(starts[0].operation_id, starts[1].operation_id);
}

#[tokio::test]
async fn creation_reuses_only_the_same_unsettled_operation() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    t.show_home();
    for (alias, mode) in [
        ("alias-one", "Code"),
        ("alias-two", "Code"),
        ("alias-three", "Plan"),
    ] {
        if alias == "alias-two" {
            t.abandon_home_draft();
        }
        let body = json!({"id":alias,"agent":format!("Claude · {mode}"),"model":{"providerID":"claude","id":"a"}});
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
        Some(json!({"id":alias,"agent":"Claude · Code","model":{"providerID":"claude","id":"a"}})),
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
    json!({"id":"ses_local","agent":"Claude · Code","model":{"providerID":"claude","id":"a"}})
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

#[tokio::test]
async fn auto_is_offered_once_without_displacing_the_current_mode() {
    use crate::opencode_transport::tests::get;
    for named in [false, true] {
        let mut backend = driver();
        if named {
            backend
                .catalog
                .as_mut()
                .unwrap()
                .modes
                .push(serde_json::from_value(json!({"id":"auto","name":"Automatic"})).unwrap());
        }
        let (t, _) = setup_with_backend(backend);
        open(&t).await;
        let agents = get(&t, "agent?location%5Bdirectory%5D=%2Fdemo").await;
        assert_eq!(agents["location"]["directory"], "/demo");
        let rows = agents["data"].as_array().unwrap();
        assert_eq!(
            rows.iter().filter(|a| a["id"] == "Claude · Auto").count(),
            1
        );
        if !named {
            assert_eq!(rows[0]["name"], "Claude · Auto");
        }
        assert_eq!(
            get(&t, "session/ses_demo").await["data"]["agent"],
            "Claude · Code"
        );
    }
}

#[tokio::test]
async fn an_unanswered_read_and_change_have_distinct_outcomes() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    backend
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let home = t.home_context().unwrap();
    assert_eq!(
        t.start_options(&home, home.workspace.as_deref().unwrap())
            .await
            .unwrap_err(),
        "The Mac didn't answer. Try again."
    );
    t.pick_model(Some("ses_demo"), "claude", "b", "B");
    let model = json!({"model":{"providerID":"claude","id":"b"}});
    let response = send(&t, "session/ses_demo/model", Some(model)).await;
    assert_eq!(response.status, 400);
    let message: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        message["message"],
        "The change may have been made. Open the list to see."
    );
    assert!(backend.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn home_catalog_waits_for_a_list_refresh_without_returning_a_placeholder() {
    use crate::opencode_transport::tests::get;
    let (t, backend) = setup_with_backend(empty_mac(true, false));
    assert!(t.refresh_sessions().await);
    let navigation = t.session_navigation.lock().await;
    let mut agents = std::pin::pin!(get(&t, "agent"));
    let mut models = std::pin::pin!(get(&t, "model"));
    assert!(futures_util::poll!(&mut agents).is_pending());
    assert!(futures_util::poll!(&mut models).is_pending());
    drop(navigation);
    let (agents, models) = tokio::join!(agents, models);
    assert_eq!(agents["data"][0]["id"], "Claude · Auto");
    assert_eq!(models["data"][0]["providerID"], "claude");
    assert_eq!(backend.tools.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn home_uses_the_label_or_locality_and_omits_history_models() {
    use crate::opencode_transport::tests::get;
    let (t, _) = setup_with_backend(empty_mac(false, false));
    t.refresh_sessions().await;
    get(&t, "agent").await;
    assert_eq!(t.start_folder().as_deref(), Some("/demo"));
    assert_eq!(t.start_location(), "");
    t.lock().selection.machines.as_mut().unwrap()[0].label = Some("Studio Mac".into());
    assert_eq!(t.start_location(), "Studio Mac");
    let models = get(&t, "model").await;
    assert!(
        models["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] != "unreported")
    );
}

#[tokio::test]
async fn opening_or_prompting_the_created_session_ends_the_home_retry() {
    for (open_session, send_prompt) in [(true, false), (false, true), (true, true), (false, false)]
    {
        let (t, backend) = setup_with_backend(Backend {
            create_child: true,
            ..driver()
        });
        open(&t).await;
        t.show_home();
        assert_eq!(send(&t, "session", Some(first_start())).await.status, 200);
        let refused = json!({"text":"draft","files":[{"name":"sample.png","uri":"data:image/png;base64,YWJj"}]});
        assert_eq!(
            send(&t, "session/ses_local/prompt", Some(refused))
                .await
                .status,
            400
        );
        assert!(backend.commands.lock().unwrap().is_empty());
        if open_session {
            t.show_home();
            assert!(t.open_session("ses_1").await);
        }
        if send_prompt {
            assert_eq!(
                send(&t, "session/ses_1/prompt", Some(json!({"text":"in A"})))
                    .await
                    .status,
                200
            );
            assert_eq!(
                backend.commands.lock().unwrap()[0].target.session_id,
                "ses_1"
            );
        }
        t.show_home();
        if !open_session && !send_prompt {
            t.abandon_home_draft();
        }
        let mut next = first_start();
        next["id"] = json!("ses_next");
        assert_eq!(send(&t, "session", Some(next)).await.status, 200);
        let starts = backend.starts.lock().unwrap();
        assert_eq!(
            starts.len(),
            2,
            "opened={open_session} prompted={send_prompt}"
        );
        assert_ne!(starts[0].operation_id, starts[1].operation_id);
    }
}

#[tokio::test]
async fn picker_gets_remote_locality_without_replacing_a_supplied_name() {
    for (local, label, expected) in [
        (false, None, "another Mac"),
        (true, None, "this Mac"),
        (false, Some("Studio"), "Studio"),
    ] {
        let mut backend = empty_mac(local, false);
        let list = backend.directory.as_mut().unwrap();
        let machine = &mut list.machines.as_mut().unwrap()[0];
        machine.label = label.map(str::to_owned);
        list.sessions.push(serde_json::from_value(json!({"sessionId":"ses_remote","machineId":"m","title":"Demo","endpoint":machine.endpoints[0]})).unwrap());
        let (t, _) = setup_with_backend(backend);
        assert!(t.refresh_sessions().await);
        assert_eq!(
            t.listed("ses_remote").unwrap().1.machine_label.as_deref(),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn later_confirmation_of_an_uncertain_first_prompt_ends_the_retry() {
    use agentstudio_gateway_contract::session_command_wire::{
        SessionCommandOutcome, SessionCommandResult, SessionCommandStatusArguments,
    };
    let (t, backend) = setup_with_backend(Backend {
        create_child: true,
        command_reply: Some((SessionCommandOutcome::CannotTellYet, None)),
        ..driver()
    });
    open(&t).await;
    t.show_home();
    assert_eq!(send(&t, "session", Some(first_start())).await.status, 200);
    assert_eq!(
        send(
            &t,
            "session/ses_local/prompt",
            Some(json!({"text":"hello"}))
        )
        .await
        .status,
        409
    );
    let command = backend.commands.lock().unwrap()[0].clone();
    let command_id = command.request["requestId"].as_str().unwrap().to_owned();
    t.show_home();
    assert!(t.lock().selection.attempt.is_some());
    *backend.status_reply.lock().unwrap() = Some(SessionCommandResult {
        command_id: command_id.clone(),
        outcome: SessionCommandOutcome::OnRecord { receipt: 1 },
        returned_text: None,
        router_reply: None,
    });
    t.check_status(SessionCommandStatusArguments {
        target: command.target,
        command_id,
    })
    .await;
    let mut next = first_start();
    next["id"] = json!("ses_next");
    assert_eq!(send(&t, "session", Some(next)).await.status, 200);
    assert_eq!(backend.starts.lock().unwrap().len(), 2);
    assert_eq!(backend.commands.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn mismatched_home_model_names_the_agent_even_outside_the_catalog() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    t.show_home();
    let mut input = first_start();
    input["model"] = json!({"providerID":"codex","id":"chosen"});
    let response = send(&t, "session", Some(input)).await;
    assert_eq!(response.status, 400);
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body["message"],
        "This model is Codex's. Choose Codex first."
    );
    assert!(backend.starts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_missing_directory_never_proves_locality() {
    for label in [None, Some("this-mac"), Some("this Mac"), Some("  ")] {
        let (t,_) = setup_with_backend(Backend{directory:Some(serde_json::from_value(json!({"sessions":[{"sessionId":"ses_demo","machineId":"m","machineLabel":label,"title":"Demo","endpoint":{"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"}}]})).unwrap()),..driver()});
        send(&t, "session", None).await;
        assert_eq!(t.prompt_machine(None), "another Mac");
        assert_eq!(t.prompt_machine(Some("ses_demo")), "another Mac");
        assert_eq!(
            t.session_mac(&t.listed("ses_demo").unwrap().0),
            "another Mac"
        );
    }
}

#[tokio::test]
async fn home_lists_only_the_selected_machines_workspaces() {
    const LOCAL: &str = "01938a3e-7c2d-7a11-8b22-334455667751";
    const REMOTE: &str = "01938a3e-7c2d-7a11-8b22-334455667752";
    const MISSING_SESSION: &str = "01938a3e-7c2d-7a11-8b22-334455667753";
    let mut backend = empty_mac(true, true);
    let mut wire = serde_json::to_value(backend.directory.take().unwrap()).unwrap();
    wire["machines"][0]["machineId"] = json!(LOCAL);
    let mut other = wire["machines"][0].clone();
    other["machineId"] = json!(REMOTE);
    other["thisMac"] = json!(false);
    other["endpoints"][0]["endpointId"] = json!("remote");
    wire["machines"].as_array_mut().unwrap().push(other);
    wire["workspaces"][0]["machineId"] = json!(LOCAL);
    wire["workspaces"][1]["machineId"] = json!(REMOTE);
    for (machine, index) in [(LOCAL, 0), (REMOTE, 1)] {
        let (t, _) = setup_with_backend(Backend {
            directory: Some(serde_json::from_value(wire.clone()).unwrap()),
            ..driver()
        });
        // A window resuming a session that disappeared falls back to Home on its Mac.
        let t = t.with_launch_machine(Some(MISSING_SESSION.into()), Some(machine.into()));
        assert!(t.refresh_sessions().await);
        let navigation = t.begin_focus_navigation(MISSING_SESSION);
        assert!(
            !t.open_session_with_navigation(MISSING_SESSION, navigation)
                .await
        );
        let home = t.home_context().unwrap();
        assert_eq!(home.machine, machine);
        assert_eq!(
            json!(home.workspaces),
            json!([wire["workspaces"][index]["workspaceId"]])
        );
    }
}

#[tokio::test]
async fn codex_disconnection_has_one_reason_and_never_sends() {
    use agentstudio_gateway_contract::session_commands_ext_wire::client::{
        ActionAvailability, ActionReason, AgentProgram,
    };
    let mut peer = driver();
    let caps = peer.catalog.as_mut().unwrap();
    caps.agent_program = AgentProgram::Codex;
    assert!(!crate::client_selection::codex_disconnected(caps));
    let blocked = ActionAvailability::No(ActionReason::RouterNotConnected);
    caps.can.change_settings = blocked;
    caps.can.find_files = blocked;
    caps.can.fork = blocked;
    caps.can.compact = blocked;
    caps.can.attach = blocked;
    let (t, b) = setup_with_backend(peer);
    open(&t).await;
    let reason = "The Router isn't connected to Codex yet. Open this chat in Codex.";
    assert_eq!(t.catalog_notice().as_deref(), Some(reason));
    assert_eq!(t.send_block("ses_demo"), Some(reason));
    let mut notices = t.events.subscribe();
    let _ = send(&t, "fs/find?query=main", None).await;
    let notice = notices.try_recv().unwrap();
    assert!(std::str::from_utf8(&notice).unwrap().contains(reason));
    for (verb, body) in [
        ("compact", json!({})),
        ("fork", json!({})),
        ("agent", json!({"agent":"Codex · Plan"})),
        ("model", json!({"model":{"providerID":"codex","id":"a"}})),
        ("prompt", json!({"text":"draft"})),
        ("prompt", json!({"text":"draft","delivery":"queue"})),
        (
            "prompt",
            json!({"text":"draft","files":[{"name":"doc.png","uri":"data:image/png;base64,YWJj"}]}),
        ),
    ] {
        let response = send(&t, &format!("session/ses_demo/{verb}"), Some(body)).await;
        assert!(response.status >= 400, "{verb}");
        let value: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(value["message"], reason, "{verb}");
    }
    assert!(b.commands.lock().unwrap().is_empty());
    assert!(b.tools.lock().unwrap().is_empty());
    t.show_home();
    assert_eq!(t.send_block("ses_demo"), None);
}

#[path = "mode_change_test.rs"]
mod mode_change;

#[path = "project_history_test.rs"]
mod project_history;

#[tokio::test]
async fn reconnect_with_a_partial_catalog_keeps_the_last_label_until_a_real_report() {
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    let caps = backend.catalog.clone().unwrap();
    let mut screen = t.lock();
    let target = screen.focused.clone().unwrap();
    t.install_choices(&mut screen, &target, caps.clone(), false);
    screen.selection.stale_choices = Some(target.clone());
    for placeholder in [None, Some("default".into())] {
        let mut cold = caps.clone();
        cold.current.model = placeholder;
        t.install_choices(&mut screen, &target, cold, false);
        assert_eq!(screen.selection.stale_choices.as_ref(), Some(&target));
        assert_eq!(
            screen.selection.last_known[&target],
            "Last known · Code · A"
        );
    }
    t.install_choices(&mut screen, &target, caps, false);
    assert!(screen.selection.stale_choices.is_none());
}
