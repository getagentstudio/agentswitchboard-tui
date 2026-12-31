use crate::{
    opencode_transport::tests::{get, open, send, setup_with_backend},
    session_settings::tests::driver,
};
use agentstudio_gateway_contract::session_commands_ext_wire::{
    ClientTool,
    client::{ActionAvailability, ActionReason, AgentLoadState},
};
use serde_json::json;

#[tokio::test]
async fn an_unloaded_report_with_choices_has_one_default_with_the_shared_efforts() {
    let mut backend = driver();
    let caps = backend.catalog.as_mut().unwrap();
    caps.state = AgentLoadState::NotLoaded;
    caps.current.model = None;
    caps.models.push(
        serde_json::from_value(json!({
            "name":"B", "id":"b", "efforts":["high","low"]
        }))
        .unwrap(),
    );
    let (t, _) = setup_with_backend(backend);
    open(&t).await;
    let models = get(&t, "model").await;
    assert_eq!(models["data"][0]["id"], "default");
    assert_eq!(models["data"][0]["variants"], json!([{"id":"high"}]));
    assert_eq!(models["data"][1]["id"], "a");
    assert_eq!(models["data"][2]["id"], "b");
}

#[tokio::test]
async fn unloaded_chat_uses_endpoint_modes_and_applies_a_pick_once() {
    for not_loaded_reason in [false, true] {
        let mut backend = driver();
        let caps = backend.catalog.as_mut().unwrap();
        caps.state = AgentLoadState::NotLoaded;
        caps.models.clear();
        caps.modes.clear();
        if not_loaded_reason {
            caps.can.change_settings = ActionAvailability::No(ActionReason::NotLoaded);
        }
        let (t, b) = setup_with_backend(backend);
        open(&t).await;
        let target = t.lock().focused.clone().unwrap();
        t.refresh_choices(target.clone(), true).await;
        assert_eq!(t.catalog_notice(), None);
        assert_eq!(get(&t, "agent").await["data"][2]["name"], "Claude · Plan");
        assert_eq!(get(&t, "provider").await["data"][0]["name"], "");
        t.pick_mode("ses_demo", "Claude · Plan");
        let model = json!({"model":{"providerID":"claude","id":"default"}});
        assert_eq!(
            send(&t, "session/ses_demo/model", Some(model)).await.status,
            204
        );
        let calls = b.tools.lock().unwrap();
        assert!(
            matches!(calls.as_slice(),[ClientTool::SessionStartOptions{endpoint,workspace_id},ClientTool::SessionSettingsChange{target:chat,mode:Some(mode),model:None,effort:None}] if endpoint==&target.endpoint && workspace_id=="01938a3e-7c2d-7a11-8b22-334455667741" && chat==&target && mode=="plan"),
            "{calls:?}"
        );
    }
}

#[tokio::test]
async fn late_options_cannot_replace_an_upgrade_or_pollute_its_cache() {
    let (t, b) = setup_with_backend(driver());
    open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    let mut cold = b.catalog.clone().unwrap();
    cold.models.clear();
    cold.modes.clear();
    cold.state = AgentLoadState::NotLoaded;
    *b.catalog_override.lock().unwrap() = Some(cold.clone());
    let hold = std::sync::Arc::new(tokio::sync::Notify::new());
    *b.hold_options.lock().unwrap() = Some(hold.clone());
    // Isolate a new machine, with no history despite the identical program.
    t.lock().selection.last.as_mut().unwrap().machine_id = "other".into();
    let mut old = std::pin::pin!(t.refresh_choices(target.clone(), true));
    assert!(futures_util::poll!(&mut old).is_pending());
    assert!(b.hold_options.lock().unwrap().is_none());
    *b.catalog_override.lock().unwrap() = None;
    t.refresh_choices(target.clone(), true).await;
    hold.notify_one();
    old.await;
    assert_eq!(get(&t, "model").await["data"][0]["name"], "A");
    cold.current.model = None;
    *b.catalog_override.lock().unwrap() = Some(cold);
    t.refresh_choices(target.clone(), true).await;
    let models = get(&t, "model").await;
    assert_eq!(models["data"][0]["id"], "default");
    assert_eq!(models["data"][0]["name"], "Last known · Code · A");
    assert_eq!(models["data"][0]["variants"], json!([{"id":"high"}]));
    assert_eq!(models["data"][1]["name"], "A");
    let agents = get(&t, "agent").await;
    assert_eq!(agents["data"][2]["id"], "Claude · Plan");
    assert_eq!(agents["data"][3]["id"], "Claude");
    assert_eq!(agents["data"][3]["hidden"], true);
    assert_eq!(
        send(
            &t,
            "session/ses_demo/agent",
            Some(json!({"agent":"Claude"}))
        )
        .await
        .status,
        204
    );
    assert_eq!(
        t.lock().selection.current.as_ref().unwrap().1.current.model,
        None
    );
    t.pick_model(Some("ses_demo"), "claude", "missing", "Missing");
    let missing = json!({"model":{"providerID":"claude","id":"missing"}});
    assert_eq!(
        send(&t, "session/ses_demo/model", Some(missing))
            .await
            .status,
        400
    );
    t.pick_model(Some("ses_demo"), "claude", "a", "A");
    t.pick_effort(Some("ses_demo"), "claude", Some("high"));
    let model = json!({"model":{"providerID":"claude","id":"a","variant":"high"}});
    assert_eq!(
        send(&t, "session/ses_demo/model", Some(model)).await.status,
        204
    );
    let calls = b.tools.lock().unwrap();
    assert!(
        matches!(calls.as_slice(),[ClientTool::SessionStartOptions{..},ClientTool::SessionSettingsChange{target:chat,model:Some(id),effort:Some(effort),mode:None}] if chat==&target && id=="a" && effort=="high"),
        "{calls:?}"
    );
}

#[tokio::test]
async fn rejected_settings_do_not_request_endpoint_choices() {
    let mut backend = driver();
    let caps = backend.catalog.as_mut().unwrap();
    caps.state = AgentLoadState::NotLoaded;
    caps.can.change_settings = ActionAvailability::No(ActionReason::NotOwner);
    caps.models.clear();
    caps.modes.clear();
    let (t, b) = setup_with_backend(backend);
    open(&t).await;
    t.load_focused_choices("ses_demo").await;
    assert_eq!(
        t.catalog_notice().as_deref(),
        Some(agstui_projection::router_reason_words::CHOICES_REFUSED)
    );
    assert!(b.tools.lock().unwrap().is_empty());
}

#[tokio::test]
async fn reconnect_with_a_partial_catalog_keeps_the_last_label_until_a_real_report() {
    use agstui_driving_core::session_choices::SessionChoicesEvent;
    let (t, backend) = setup_with_backend(driver());
    open(&t).await;
    let caps = backend.catalog.clone().unwrap();
    let mut screen = t.lock();
    let target = screen.focused.clone().unwrap();
    t.install_choices(&mut screen, &target, caps.clone(), false);
    screen
        .selection
        .choices
        .apply(SessionChoicesEvent::ConnectionLost);
    for placeholder in [None, Some("default".into())] {
        let mut cold = caps.clone();
        cold.current.model = placeholder;
        t.install_choices(&mut screen, &target, cold, false);
        assert!(screen.selection.stale_report());
        assert_eq!(
            screen.selection.last_known[&target],
            "Last known · Code · A"
        );
    }
    t.install_choices(&mut screen, &target, caps, false);
    assert!(!screen.selection.stale_report());
}

#[tokio::test]
async fn empty_refresh_keeps_the_label_and_retries_on_the_injected_clock() {
    use std::{sync::Arc, time::Duration};
    let (mut t, b) = setup_with_backend(driver());
    let clock = Arc::new(agentstudio_test_support::ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    t.load_focused_choices("ses_demo").await;
    let mut empty = b.catalog.clone().unwrap();
    empty.models.clear();
    empty.modes.clear();
    *b.catalog_override.lock().unwrap() = Some(empty);
    t.load_focused_choices("ses_demo").await;
    assert_eq!(
        get(&t, "model").await["data"][0]["name"],
        "Last known · Code · A"
    );
    let retry = t.lock().selection.choices_retry.take().unwrap();
    *b.catalog_override.lock().unwrap() = None;
    clock.advance(Duration::from_secs(1));
    retry.await.unwrap();
    assert_eq!(get(&t, "model").await["data"][0]["name"], "A");
}

#[tokio::test]
async fn home_options_keep_the_provider_and_warm_only_the_matching_program() {
    use agentstudio_gateway_contract::session_commands_ext_wire::client::AgentProgram;
    let mut backend = driver();
    let caps = backend.catalog.as_mut().unwrap();
    caps.state = AgentLoadState::NotLoaded;
    caps.models.clear();
    caps.modes.clear();
    let (t, b) = setup_with_backend(backend);
    assert!(t.refresh_sessions().await);
    assert_eq!(get(&t, "provider").await["data"][0]["name"], "Claude");
    assert!(
        t.lock()
            .selection
            .fallback_catalog("m", AgentProgram::Cursor)
            .is_none()
    );
    assert!(t.open_session("ses_demo").await);
    t.load_focused_choices("ses_demo").await;
    assert_eq!(get(&t, "provider").await["data"][0]["name"], "");
    assert_eq!(get(&t, "agent").await["data"][2]["name"], "Claude · Plan");
    assert!(matches!(
        b.tools.lock().unwrap().as_slice(),
        [ClientTool::SessionStartOptions { .. }]
    ));
}

#[tokio::test]
async fn reported_version_is_display_only_and_survives_as_last_known() {
    let mut backend = driver();
    let caps = backend.catalog.as_mut().unwrap();
    caps.current.model = Some("claude-haiku-5-5".into());
    caps.current.effort = Some("high".into());
    caps.models = serde_json::from_value(json!([
        {"id":"default","name":"Default (recommended)","efforts":["low","medium","high","max"]},
        {"id":"haiku","name":"Haiku","efforts":["low","medium","high","max"]}
    ]))
    .unwrap();
    let (t, _) = setup_with_backend(backend);
    open(&t).await;
    let models = get(&t, "model").await;
    let row = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["id"] == "claude-haiku-5-5")
        .expect("missing version");
    assert_eq!(row["name"], "claude-haiku-5-5");
    assert_eq!(row["enabled"], false);
    assert_eq!(row["status"], "deprecated");
    assert_eq!(
        row["variants"],
        json!([{"id":"low"},{"id":"medium"},{"id":"high"},{"id":"max"}])
    );
    assert_eq!(
        get(&t, "agent").await["data"][0]["model"]["id"],
        "claude-haiku-5-5"
    );
    assert_eq!(
        get(&t, "session/ses_demo").await["data"]["model"]["id"],
        "claude-haiku-5-5"
    );
    assert_eq!(
        t.composer_model("ses_demo", "claude", "Claude · Code", "default")
            .as_deref(),
        Some("claude-haiku-5-5")
    );
    let screen = t.lock();
    assert_eq!(
        screen.selection.last_known[screen.focused.as_ref().unwrap()],
        "Last known · Code · claude-haiku-5-5"
    );
}
