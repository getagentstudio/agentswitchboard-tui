use crate::{
    SwitchboardTransport,
    opencode_transport::tests::{get, setup_with_backend},
    route_backend::Backend,
};
use agentstudio_gateway_contract::session_list_wire::ListedSession;
use serde_json::json;

const HOME_MAC: &str = "m";
const OTHER_MAC: &str = "01a2a0dd-0000-7000-8000-0000000000b2";

#[tokio::test]
async fn archived_status_takes_precedence_over_a_revoked_attachment() {
    use agentstudio_gateway_contract::observation_records::{EndReason, SessionObservation};
    let (transport, _) = setup_with_backend(Backend::default());
    crate::opencode_transport::tests::open(&transport).await;
    let mut state = transport.lock();
    let target = state.focused.clone().unwrap();
    let generation = state.generation;
    state
        .attachment
        .as_mut()
        .unwrap()
        .projection
        .apply_observation(
            generation,
            SessionObservation::Ended(EndReason::NotAdmitted),
        )
        .unwrap();
    assert_eq!(
        state.action_block(&target),
        Some("This chat can't be read right now. Trying again.")
    );
    state.change_availability(&target, agstui_projection::AvailabilityEvent::Archived);
    assert_eq!(
        state.action_block(&target),
        Some("This session is archived.")
    );
    assert!(state.attachment.as_ref().unwrap().projection.revoked());
}

#[tokio::test]
async fn a_late_catalog_read_cannot_mask_a_missing_home_mac() {
    let (transport, _) = setup_with_backend(Backend {
        directory: Some(
            serde_json::from_value(json!({"sessions":[],"machines":[],"workspaces":[]})).unwrap(),
        ),
        ..Default::default()
    });
    assert!(transport.refresh_sessions().await);
    assert_eq!(
        transport.prompt_loss_reason(None).as_deref(),
        Some(crate::DISCONNECTED)
    );
    get(&transport, "agent").await;
    assert_eq!(
        transport.catalog_notice().as_deref(),
        Some(crate::READ_FAILED)
    );
    assert_eq!(
        transport.prompt_loss_reason(None).as_deref(),
        Some(crate::DISCONNECTED)
    );
}

fn elsewhere(session: &str) -> ListedSession {
    serde_json::from_value(json!({
        "sessionId":session, "machineId":OTHER_MAC, "title":"Elsewhere",
        "endpoint":{"serviceId":"00000000-0000-0000-0000-000000000002","endpointId":"claude-local"}
    }))
    .unwrap()
}

/// `ses_demo` is listed on two Macs; `ses_far` only on the other one.
async fn listed(launch: Option<(&str, &str)>) -> SwitchboardTransport {
    let (t, _) = setup_with_backend(Backend {
        listed_elsewhere: vec![elsewhere("ses_demo"), elsewhere("ses_far")],
        ..Default::default()
    });
    let (session, machine) = launch.unzip();
    let t = t.with_launch_machine(session.map(str::to_owned), machine.map(str::to_owned));
    get(&t, "session").await;
    t
}

fn machine_of(t: &SwitchboardTransport, id: &str) -> Result<String, u16> {
    t.listed(id)
        .map(|(_, s)| s.machine_id)
        .map_err(|r| r.status)
}

#[tokio::test]
async fn a_duplicated_session_id_resolves_only_with_the_named_mac() {
    let t = listed(None).await;
    assert_eq!(machine_of(&t, "ses_demo"), Err(409));
    assert_eq!(t.session_machine("ses_demo"), None);
    assert_eq!(machine_of(&t, "ses_far").as_deref(), Ok(OTHER_MAC));

    let t = listed(Some(("ses_demo", OTHER_MAC))).await;
    assert_eq!(machine_of(&t, "ses_demo").as_deref(), Ok(OTHER_MAC));
    assert!(t.open_session("ses_demo").await);
    assert_eq!(t.session_machine("ses_demo").as_deref(), Some(OTHER_MAC));
    // The named Mac scopes only the launch session.
    assert_eq!(machine_of(&t, "ses_far").as_deref(), Ok(OTHER_MAC));
}

#[tokio::test]
async fn a_session_named_on_a_mac_that_does_not_hold_it_is_unknown() {
    let t = listed(Some(("ses_far", HOME_MAC))).await;
    assert_eq!(machine_of(&t, "ses_far"), Err(404));
    assert!(!t.open_session("ses_far").await);
    assert_eq!(t.session_machine("ses_far"), None);
}

#[tokio::test]
async fn the_focused_listing_names_the_mac_of_a_duplicated_id() {
    let t = listed(Some(("ses_demo", HOME_MAC))).await;
    assert!(t.open_session("ses_demo").await);
    assert_eq!(t.session_machine("ses_demo").as_deref(), Some(HOME_MAC));
    assert_eq!(t.session_machine("ses_unknown"), None);
}

#[tokio::test]
async fn composer_waits_for_focus_but_not_for_a_directory_refresh() {
    let (transport, _) = setup_with_backend(Backend::default());
    crate::opencode_transport::tests::open(&transport).await;
    let navigation = transport.list_refresh_lock.lock().await;
    assert!(
        !transport
            .lock()
            .core
            .apply(agstui_driving_core::DriveEvent::RequestSessionList {
                arguments: transport.list_arguments(),
                now_ms: 0,
            })
            .is_empty()
    );
    let focus = transport.begin_focus_navigation("ses_demo");
    let mut info = std::pin::pin!(transport.settled_focused_info("ses_demo"));
    assert!(futures_util::poll!(&mut info).is_pending());
    drop(focus);
    let std::task::Poll::Ready(Some(row)) = futures_util::poll!(&mut info) else {
        panic!("directory blocked the attached composer")
    };
    assert_eq!(row.id.as_str(), "ses_demo");
    for path in ["agent", "model"] {
        let mut read = std::pin::pin!(get(&transport, path));
        assert!(
            futures_util::poll!(&mut read).is_ready(),
            "directory blocked {path}"
        );
    }
    drop(navigation);
}

#[tokio::test]
async fn listed_codex_without_a_log_refuses_locally_and_recovers_on_real_choices() {
    use crate::{
        opencode_transport::tests::{get, send, setup_with_backend},
        route_backend::Backend,
    };
    use agentstudio_gateway_contract::session_commands_ext_wire::client::AgentProgram;
    use serde_json::json;
    use std::sync::atomic::Ordering;
    let reason = agstui_projection::router_reason_words::CODEX_DISCONNECTED;
    for loadable in [true, false] {
        let (t, b) = setup_with_backend(Backend {
            capability_ending: Some("refused"),
            directory: Some(codex_directory(true)),
            ..Default::default()
        });
        assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
        let target = t.lock().focused.clone().unwrap();
        for _ in 0..2 {
            let page = get(&t, "session/ses_demo/message").await;
            assert_eq!(page["data"], json!([]));
        }
        assert_eq!(t.lost_at_ms(), None);
        assert_eq!(t.send_block("ses_demo"), Some(reason));
        assert_eq!(t.catalog_notice().as_deref(), Some(reason));
        assert!(t.attached.borrow().is_none());
        let _ = get(&t, "permission/request").await;
        let _ = get(&t, "fs/find?query=demo").await;
        for (verb, input) in [
            ("compact", json!({})),
            ("fork", json!({})),
            ("agent", json!({"agent":"Codex"})),
            (
                "model",
                json!({"model":{"id":"default","providerID":"codex"}}),
            ),
            ("prompt", json!({"text":"draft"})),
        ] {
            let response = send(&t, &format!("session/ses_demo/{verb}"), Some(input)).await;
            let body: serde_json::Value =
                serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            assert_eq!(body["message"], reason, "{verb} {body}");
        }
        assert_eq!(b.page_calls.load(Ordering::SeqCst), 2);
        assert_eq!(b.approval_calls.load(Ordering::SeqCst), 0);
        assert_eq!(b.catalog_reads.load(Ordering::SeqCst), 1);
        assert!(b.commands.lock().unwrap().is_empty());
        assert!(b.tools.lock().unwrap().is_empty());
        let mut caps = crate::session_settings::tests::driver().catalog.unwrap();
        caps.agent_program = AgentProgram::Codex;
        if loadable {
            caps.state=agentstudio_gateway_contract::session_commands_ext_wire::client::AgentLoadState::NotLoaded;
        }
        *b.catalog_override.lock().unwrap() = Some(caps);
        if loadable {
            assert!(t.open_session("ses_demo").await);
        } else {
            t.refresh_picker(Some(target)).await;
        }
        assert_eq!(t.send_block("ses_demo"), None);
        assert_eq!(get(&t, "session/ses_demo/message").await["data"], json!([]));
        assert_eq!(b.page_calls.load(Ordering::SeqCst), 3);
        assert!(t.attached.borrow().is_some());
    }
}

#[tokio::test]
async fn codex_driving_refusal_keeps_history_readable_and_the_warning_in_the_composer() {
    use agentstudio_gateway_contract::session_commands_ext_wire::client::{
        ActionAvailability, ActionReason, AgentProgram,
    };
    use std::sync::atomic::Ordering::SeqCst;
    for (newest, unavailable) in [(2, false), (0, false), (0, true)] {
        let mut peer = crate::session_settings::tests::driver();
        peer.directory = Some(codex_directory(true));
        let caps = peer.catalog.as_mut().unwrap();
        caps.agent_program = AgentProgram::Codex;
        caps.can.change_settings = ActionAvailability::No(ActionReason::RouterNotConnected);
        peer.newest_order.store(newest, SeqCst);
        peer.page_unavailable.store(unavailable, SeqCst);
        let (transport, backend) = setup_with_backend(peer);
        assert!(transport.refresh_sessions().await && transport.open_session("ses_demo").await);
        let page = get(&transport, "session/ses_demo/message").await;
        assert_eq!(backend.page_calls.load(SeqCst), 1);
        let reason = "Codex chats can't be driven from this TUI yet. Open this chat in Codex.";
        assert_eq!(transport.send_block("ses_demo"), Some(reason));
        assert!(!page.to_string().contains(reason));
        if newest > 0 {
            assert_eq!(page["data"][0]["id"], "saved:h:item:m2");
            assert_eq!(page["data"][1]["id"], "saved:h:item:m1");
        } else {
            assert_eq!(page["data"], json!([]));
        }
        assert!(transport.attached.borrow().is_none());
        assert!(backend.commands.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_real_outage_is_never_the_missing_codex_log_notice() {
    use std::sync::atomic::Ordering;
    let endpoint =
        json!({"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"});
    let directory = json!({
        "sessions":[{"machineId":"test","title":"demo","sessionId":"ses_demo","endpoint":endpoint}],
        "machines":[{"machineId":"test","endpoints":[endpoint],"thisMac":false,"reachable":false}]
    });
    let (t, backend) = setup_with_backend(Backend {
        capability_ending: Some("unavailable"),
        directory: Some(serde_json::from_value(directory).unwrap()),
        ..Default::default()
    });
    backend.page_unavailable.store(true, Ordering::SeqCst);
    assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
    let page = get(&t, "session/ses_demo/message").await;
    assert_eq!(t.send_block("ses_demo"), None);
    assert_eq!(page["data"][0]["description"], crate::READ_FAILED);
    assert!(t.lost_at_ms().is_some());
    assert_eq!(
        t.prompt_loss_reason(Some("ses_demo")).as_deref(),
        Some(crate::DISCONNECTED)
    );

    let (t, _) = setup_with_backend(Backend {
        capability_ending: Some("refused"),
        directory: Some(codex_directory(true)),
        ..Default::default()
    });
    assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
    assert!(t.send_block("ses_demo").is_some());
    t.relay_closed();
    assert_eq!(t.send_block("ses_demo"), None);
    assert_eq!(
        t.prompt_loss_reason(Some("ses_demo")).as_deref(),
        Some(crate::DISCONNECTED)
    );
}

fn codex_directory(
    reachable: bool,
) -> agentstudio_gateway_contract::session_list_wire::SessionListReply {
    let endpoint =
        json!({"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"codex-local"});
    serde_json::from_value(json!({
        "sessions":[{"machineId":"test","title":"demo","sessionId":"ses_demo","endpoint":endpoint}],
        "machines":[{"machineId":"test","endpoints":[endpoint],"thisMac":false,"reachable":reachable}]
    })).unwrap()
}

#[tokio::test]
async fn stale_reachability_does_not_hide_a_real_codex_outage() {
    use std::sync::atomic::Ordering;
    for ending in ["offline", "unavailable", "refused"] {
        let (t, b) = setup_with_backend(Backend {
            capability_ending: Some(ending),
            directory: (ending != "refused").then(|| codex_directory(true)),
            ..Default::default()
        });
        b.page_unavailable.store(true, Ordering::SeqCst);
        assert!(t.refresh_sessions().await && t.open_session("ses_demo").await);
        let page = get(&t, "session/ses_demo/message").await;
        assert_eq!(page["data"][0]["description"], crate::READ_FAILED);
        assert!(t.with_projection(|p| p.observation_lost()).unwrap());
        assert!(t.attached.borrow().is_some());
        assert_eq!(t.send_block("ses_demo"), None);
        assert_eq!(
            t.prompt_loss_reason(Some("ses_demo")).as_deref(),
            Some(crate::DISCONNECTED)
        );
        if ending == "refused" {
            assert_eq!(
                t.catalog_notice().as_deref(),
                Some(agstui_projection::router_reason_words::CHOICES_REFUSED)
            );
        }
    }
}

#[tokio::test]
async fn launch_lookup_names_checked_machines_and_cross_machine_matches() {
    use crate::LaunchLookup;
    let endpoint =
        json!({"serviceId":"00000000-0000-0000-0000-000000000001","endpointId":"claude-local"});
    let directory = serde_json::from_value(json!({
        "sessions":[
            {"machineId":HOME_MAC,"title":"Local chat","sessionId":"ses_local","endpoint":endpoint},
            {"machineId":OTHER_MAC,"title":"Remote chat","sessionId":"ses_remote","endpoint":endpoint},
            {"machineId":HOME_MAC,"title":"Shared local","sessionId":"ses_both","endpoint":endpoint},
            {"machineId":OTHER_MAC,"title":"Shared remote","sessionId":"ses_both","endpoint":endpoint}
        ],
        "machines":[
            {"machineId":HOME_MAC,"label":"studio-mac.local","endpoints":[endpoint],"thisMac":true,"reachable":true},
            {"machineId":OTHER_MAC,"label":"remote-mac.local","endpoints":[endpoint],"thisMac":false,"reachable":true}
        ]
    }))
    .unwrap();
    let (t, _) = setup_with_backend(Backend {
        directory: Some(directory),
        ..Default::default()
    });
    assert!(t.refresh_sessions().await);
    assert_eq!(
        t.lookup_launch_session("ses_local", None),
        LaunchLookup::Found
    );
    assert_eq!(
        t.lookup_launch_session("ses_remote", Some(OTHER_MAC)),
        LaunchLookup::Found
    );
    assert_eq!(
        t.lookup_launch_session("ses_remote", Some(HOME_MAC)),
        LaunchLookup::OnOtherMachine {
            requested: "studio-mac".into(),
            other: "remote-mac".into(),
        }
    );
    assert_eq!(
        t.lookup_launch_session("ses_both", None),
        LaunchLookup::Ambiguous {
            machines: "studio-mac, remote-mac".into(),
        }
    );
    assert_eq!(
        t.lookup_launch_session("ses_missing", None),
        LaunchLookup::Missing {
            scope: "studio-mac, remote-mac".into(),
        }
    );
    assert_eq!(
        t.lookup_launch_session("ses_missing", Some("01a2a0dd-0000-7000-8000-0000000000c3")),
        LaunchLookup::Missing {
            scope: "machine 01a2a0dd-0000-7000-8000-0000000000c3".into(),
        }
    );

    let (empty, _) = setup_with_backend(Backend {
        directory: Some(
            serde_json::from_value(json!({"sessions":[],"machines":[],"workspaces":[]})).unwrap(),
        ),
        ..Default::default()
    });
    assert!(empty.refresh_sessions().await);
    assert_eq!(empty.checked_machines_label(None), "your connected Macs");
}

#[tokio::test]
async fn open_session_with_reason_returns_specific_focus_and_lookup_failures() {
    use std::sync::atomic::Ordering;
    let (t, b) = setup_with_backend(Backend::default());
    assert!(t.refresh_sessions().await);

    let missing = t
        .open_session_with_reason("ses_missing", t.begin_focus_navigation("ses_missing"))
        .await
        .unwrap_err();
    assert_eq!(missing, "unknown session");

    b.fail_focus.store(true, Ordering::SeqCst);
    let transport_err = t
        .open_session_with_reason("ses_demo", t.begin_focus_navigation("ses_demo"))
        .await
        .unwrap_err();
    assert!(
        !transport_err.is_empty() && transport_err != "focus unavailable",
        "expected backend error reason, got {transport_err:?}"
    );

    b.fail_focus.store(false, Ordering::SeqCst);
    b.reject_focus.store(true, Ordering::SeqCst);
    let rejected = t
        .open_session_with_reason("ses_demo", t.begin_focus_navigation("ses_demo"))
        .await
        .unwrap_err();
    assert_eq!(rejected, "focus was not accepted by the gateway");

    b.reject_focus.store(false, Ordering::SeqCst);
    assert_eq!(
        t.open_session_with_reason("ses_demo", t.begin_focus_navigation("ses_demo"))
            .await,
        Ok(())
    );
}
