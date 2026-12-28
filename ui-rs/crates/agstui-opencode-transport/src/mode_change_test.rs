use super::{driver, open, send, setup_with_backend};
use agentstudio_test_support::ManualLinkClock;
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn unanswered_mode_change_returns_the_prompt_after_fifteen_seconds() {
    let mut peer = driver();
    peer.settings_gate = Some(tokio::sync::Notify::new());
    let (mut transport, backend) = setup_with_backend(peer);
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let response = send(
        &transport,
        "session/ses_demo/agent",
        Some(json!({"agent":"Claude · Plan"})),
    )
    .await;
    assert_eq!(response.status, 204);
    let mut change = std::pin::pin!(send(
        &transport,
        "session/ses_demo/model",
        Some(json!({"model":{"providerID":"claude","id":"a"}}))
    ));
    assert!(futures_util::poll!(&mut change).is_pending());
    assert_eq!(backend.tools.lock().unwrap().len(), 1);
    clock.advance(Duration::from_millis(14999));
    assert!(futures_util::poll!(&mut change).is_pending());
    clock.advance(Duration::from_millis(1));
    let std::task::Poll::Ready(reply) = futures_util::poll!(&mut change) else {
        panic!("mode change still holds the prompt at 15 seconds")
    };
    assert_eq!(reply.status, 400);
    backend.settings_gate.as_ref().unwrap().notify_one();
    assert_eq!(
        transport
            .lock()
            .selection
            .current
            .as_ref()
            .unwrap()
            .1
            .current
            .mode
            .as_deref(),
        Some("code")
    );
}

#[tokio::test]
async fn owner_only_mode_never_reaches_the_router() {
    let mut peer = driver();
    peer.catalog.as_mut().unwrap().modes.push(
        serde_json::from_value(json!({"id":"bypassPermissions","name":"Bypass Permissions"}))
            .unwrap(),
    );
    let (transport, backend) = setup_with_backend(peer);
    open(&transport).await;
    let modes = &backend.catalog.as_ref().unwrap().modes;
    let label = crate::client_selection::agent_label(
        agentstudio_gateway_contract::session_commands_ext_wire::client::AgentProgram::Claude,
        modes,
        "bypassPermissions",
    );
    let response = send(
        &transport,
        "session/ses_demo/agent",
        Some(json!({"agent":label})),
    )
    .await;
    assert_eq!(response.status, 400);
    assert!(label.contains("approval"));
    assert!(backend.tools.lock().unwrap().is_empty());
}

#[tokio::test]
async fn escape_pins_previous_mode_to_the_submitted_prompt() {
    let mut peer = driver();
    peer.settings_gate = Some(tokio::sync::Notify::new());
    let (mut transport, backend) = setup_with_backend(peer);
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    assert_eq!(
        send(
            &transport,
            "session/ses_demo/agent",
            Some(json!({"agent":"Claude · Plan"}))
        )
        .await
        .status,
        204
    );
    let mut change = std::pin::pin!(send(
        &transport,
        "session/ses_demo/model",
        Some(json!({"model":{"providerID":"claude","id":"a"}}))
    ));
    assert!(futures_util::poll!(&mut change).is_pending());
    clock.advance(Duration::from_millis(1999));
    assert!(futures_util::poll!(&mut change).is_pending());
    assert_eq!(transport.mode_wait_line(), None);
    clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut change).is_pending());
    assert_eq!(
        transport.mode_wait_line(),
        Some("Waiting for the mode change · Esc sends with the mode before")
    );
    assert!(!transport.send_with_previous_mode("other"));
    assert!(transport.send_with_previous_mode("ses_demo"));
    assert_eq!(change.await.status, 204);
    assert_eq!(transport.mode_wait_line(), None);
    let _reply = send(
        &transport,
        "session/ses_demo/prompt",
        Some(json!({"text":"keep me"})),
    )
    .await;
    assert!(
        transport.sending_previous_mode("ses_demo"),
        "the prompt reached the peer before the UI restored the mode"
    );
    assert!(transport.take_selection_refusal("ses_demo"));
    assert!(!transport.sending_previous_mode("ses_demo"));
    let calls = backend.commands.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].request["action"]["settings"],
        json!({"mode":"code"})
    );
    assert_eq!(calls[0].request["action"]["parts"][0]["text"], "keep me");
}

#[tokio::test]
async fn every_mode_refusal_restores_the_choice_and_allows_an_unchanged_retry() {
    for reason in [
        "needsApproval",
        "notOffered",
        "agentRefused",
        "notOpen",
        "notKnown",
        "turnRunning",
    ] {
        let (transport, backend) = setup_with_backend(driver());
        open(&transport).await;
        *backend.settings_reply.lock().unwrap() = Some(
            json!({"applied":{},"current":{"mode":"code","model":"a"},"refused":{"setting":"mode","reason":reason,"detail":"unrelated words"}}),
        );
        let select = |name: &str| json!({"agent":format!("Claude · {name}")});
        let model = json!({"model":{"providerID":"claude","id":"a"}});
        assert_eq!(
            send(&transport, "session/ses_demo/agent", Some(select("Plan")))
                .await
                .status,
            204
        );
        assert_eq!(
            send(&transport, "session/ses_demo/model", Some(model.clone()))
                .await
                .status,
            400
        );
        assert!(!transport.take_selection_refusal("other"));
        assert!(transport.take_selection_refusal("ses_demo"), "{reason}");
        assert!(!transport.take_selection_refusal("ses_demo"));
        assert_eq!(
            send(&transport, "session/ses_demo/agent", Some(select("Code")))
                .await
                .status,
            204
        );
        assert_eq!(
            send(&transport, "session/ses_demo/model", Some(model))
                .await
                .status,
            204
        );
        assert_eq!(backend.tools.lock().unwrap().len(), 1);
    }
}
