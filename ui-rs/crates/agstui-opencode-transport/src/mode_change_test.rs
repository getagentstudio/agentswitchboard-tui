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
    assert_eq!(transport.mode_wait_line(), Some("Mode not confirmed"));
    clock.advance(Duration::from_secs(1));
    let mut landed = backend.catalog.clone().unwrap();
    landed.current.mode = Some("plan".into());
    *backend.catalog_override.lock().unwrap() = Some(landed);
    backend.settings_gate.as_ref().unwrap().notify_one();
    tokio::task::yield_now().await;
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
        Some("plan")
    );
    assert_eq!(transport.mode_wait_line(), None);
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
async fn escape_returns_the_draft_but_still_observes_the_mode_reply() {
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
        Some("Waiting for the mode change · Esc to stop waiting")
    );
    assert!(!transport.stop_mode_wait("other"));
    assert!(transport.stop_mode_wait("ses_demo"));
    assert_eq!(change.await.status, 400);
    assert_eq!(transport.mode_wait_line(), Some("Mode not confirmed"));
    let mut landed = backend.catalog.clone().unwrap();
    landed.current.mode = Some("plan".into());
    *backend.catalog_override.lock().unwrap() = Some(landed);
    assert!(backend.commands.lock().unwrap().is_empty());
    assert!(transport.take_selection_refusal("ses_demo"));
    backend.settings_gate.as_ref().unwrap().notify_one();
    tokio::task::yield_now().await;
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
        Some("plan")
    );
    assert!(backend.commands.lock().unwrap().is_empty());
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

async fn late_history(delay: u64, escape: bool, landed: bool, away: bool) {
    let mut peer = driver();
    peer.settings_gate = Some(tokio::sync::Notify::new());
    let (mut t, b) = setup_with_backend(peer);
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    let model = || {
        send(
            &t,
            "session/ses_demo/model",
            Some(json!({"model":{"providerID":"claude","id":"a"}})),
        )
    };
    assert_eq!(
        send(
            &t,
            "session/ses_demo/agent",
            Some(json!({"agent":"Claude · Plan"}))
        )
        .await
        .status,
        204
    );
    let mut change = std::pin::pin!(model());
    assert!(futures_util::poll!(&mut change).is_pending());
    clock.advance(Duration::from_secs(if escape { 2 } else { 15 }));
    if escape {
        assert!(t.stop_mode_wait("ses_demo"));
    }
    assert_eq!(change.await.status, 400);
    if away {
        t.detach();
        open(&t).await;
    }
    let mut retry = std::pin::pin!(model());
    assert!(futures_util::poll!(&mut retry).is_pending());
    tokio::task::yield_now().await;
    clock.advance(Duration::from_secs(delay - if escape { 2 } else { 15 }));
    assert!(futures_util::poll!(&mut retry).is_pending());
    let mut caps = b.catalog.clone().unwrap();
    if landed {
        caps.current.mode = Some("plan".into());
    } else {
        *b.settings_reply.lock().unwrap() = Some(
            json!({"applied":{},"current":{"mode":"code","model":"a"},"refused":{"setting":"mode","reason":"notOffered"}}),
        );
    }
    *b.catalog_override.lock().unwrap() = Some(caps.clone());
    b.settings_gate.as_ref().unwrap().notify_one();
    tokio::task::yield_now().await;
    let std::task::Poll::Ready(answer) = futures_util::poll!(&mut retry) else {
        panic!("retry still waiting")
    };
    if answer.status == 204 {
        let _ = send(&t, "session/ses_demo/prompt", Some(json!({"text":"draft"}))).await;
        assert_eq!(caps.current.mode.as_deref(), Some("code"));
        assert_eq!(b.commands.lock().unwrap().len(), 1);
    } else {
        assert_eq!(answer.status, 400);
        assert!(
            String::from_utf8_lossy(&answer.bytes().await.unwrap())
                .contains("The mode is now Plan. Press Enter to send.")
        );
        assert!(b.commands.lock().unwrap().is_empty());
    }
    assert_eq!(
        t.lock().selection.current.as_ref().unwrap().1.current.mode,
        caps.current.mode
    );
    assert_eq!(b.tools.lock().unwrap().len(), 1);
}
#[tokio::test]
async fn answer_at_sixty_four_after_returning_to_the_chat() {
    late_history(64, false, true, true).await;
}
#[test]
fn generated_retry_never_sends_under_a_different_mode() {
    use agentstudio_test_support::{ReachTracker, campaign_settings};
    use hegel::{Hegel, generators as draw};
    const ENDS: [&str; 6] = ["escape", "timeout", "changed", "same", "returned", "stayed"];
    let mut reach = ReachTracker::new(&ENDS);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| {
        let delay = case.draw(draw::integers::<u64>().min_value(16).max_value(64));
        let flags = case.draw(draw::integers::<u8>().max_value(7));
        runtime.block_on(late_history(
            delay,
            flags & 1 != 0,
            flags & 2 != 0,
            flags & 4 != 0,
        ));
        for bit in 0..3 {
            reach.mark(ENDS[2 * bit + usize::from(flags & (1 << bit) == 0)]);
        }
    })
    .settings(campaign_settings("mode retry", 256))
    .run();
    reach.assert_all_reached();
}

#[tokio::test]
async fn second_reply_before_first_cannot_release_the_prompt() {
    let mut peer = driver();
    peer.settings_gate = Some(tokio::sync::Notify::new());
    let (t, b) = setup_with_backend(peer);
    open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    let change = |mode: &str| {
        t.change_mode(&target,agentstudio_gateway_contract::session_commands_ext_wire::ClientTool::SessionSettingsChange{target:target.clone(),mode:Some(mode.into()),model:None,effort:None})
    };
    let mut first = std::pin::pin!(change("plan"));
    assert!(futures_util::poll!(&mut first).is_pending());
    let mut second = std::pin::pin!(change("code"));
    assert!(futures_util::poll!(&mut second).is_pending());
    // Notify both but poll the second reply first.
    b.settings_gate.as_ref().unwrap().notify_waiters();
    assert!(matches!(
        futures_util::poll!(&mut second),
        std::task::Poll::Ready(Err(_))
    ));
    assert_eq!(t.mode_wait_line(), Some("Mode not confirmed"));
    let mut caps = b.catalog.clone().unwrap();
    caps.current.mode = Some("plan".into());
    *b.catalog_override.lock().unwrap() = Some(caps);
    assert!(first.await.is_err());
    tokio::task::yield_now().await;
    assert_eq!(
        t.lock()
            .selection
            .current
            .as_ref()
            .unwrap()
            .1
            .current
            .mode
            .as_deref(),
        Some("plan")
    );
    assert!(b.commands.lock().unwrap().is_empty());
}
#[tokio::test]
async fn unanswered_write_does_not_let_an_early_read_release_the_prompt() {
    use std::sync::atomic::Ordering::SeqCst;
    let mut peer = driver();
    peer.settings_gate = Some(tokio::sync::Notify::new());
    let (mut t, b) = setup_with_backend(peer);
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    let mut change=std::pin::pin!(t.change_mode(&target,agentstudio_gateway_contract::session_commands_ext_wire::ClientTool::SessionSettingsChange{target:target.clone(),mode:Some("plan".into()),model:None,effort:None}));
    assert!(futures_util::poll!(&mut change).is_pending());
    let prior = b.catalog_reads.load(SeqCst);
    clock.advance(Duration::from_secs(15));
    assert!(change.await.is_err());
    for (attempt, delay) in [1, 2, 4, 8, 16].into_iter().enumerate() {
        tokio::task::yield_now().await;
        assert_eq!(b.catalog_reads.load(SeqCst), prior + attempt + 1);
        assert_eq!(t.mode_wait_line(), Some("Mode not confirmed"));
        clock.advance(Duration::from_secs(delay));
    }
    assert!(b.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn slow_model_and_effort_reconcile_without_a_mode_hold() {
    for model_change in [true, false] {
        let mut peer = driver();
        let caps = peer.catalog.as_mut().unwrap();
        caps.models[0].efforts.push("low".into());
        caps.current.effort = Some("high".into());
        let mut other = caps.models[0].clone();
        other.id = "b".into();
        caps.models.push(other);
        peer.settings_gate = Some(tokio::sync::Notify::new());
        let (mut t, b) = setup_with_backend(peer);
        let clock = Arc::new(ManualLinkClock::new());
        t.clock = clock.clone();
        open(&t).await;
        let mut landed = b.catalog.clone().unwrap();
        let (model, effort) = if model_change {
            t.composer_model("ses_demo", "claude", "Claude · Code", "a");
            t.pick_model(Some("ses_demo"), "claude", "b");
            t.composer_model("ses_demo", "claude", "Claude · Code", "b");
            ("b", "high")
        } else {
            for effort in ["high", "low"] {
                if effort == "low" {
                    t.pick_effort(Some("ses_demo"), "claude", Some(effort));
                }
                t.draft_variant(
                    "ses_demo",
                    "claude",
                    "a",
                    "Claude · Code",
                    &landed.models[0].efforts,
                    Some(effort),
                );
            }
            ("a", "low")
        };
        let mut change = std::pin::pin!(send(
            &t,
            "session/ses_demo/model",
            Some(json!({"model":{"providerID":"claude","id":model,"variant":effort}}))
        ));
        assert!(futures_util::poll!(&mut change).is_pending());
        clock.advance(Duration::from_secs(15));
        assert!(
            matches!(futures_util::poll!(&mut change),std::task::Poll::Ready(r) if r.status==400)
        );
        assert!(t.mode_wait_line().is_none());
        let _ = send(&t, "session/ses_demo/prompt", Some(json!({"text":"draft"}))).await;
        assert_eq!(b.commands.lock().unwrap().len(), 1);
        landed.current.model = Some(model.into());
        landed.current.effort = Some(effort.into());
        *b.catalog_override.lock().unwrap() = Some(landed.clone());
        b.settings_gate.as_ref().unwrap().notify_one();
        tokio::task::yield_now().await;
        assert_eq!(
            t.lock().selection.current.as_ref().unwrap().1.current,
            landed.current
        );
    }
}

async fn recovery_history(stage: u8, report: u8, choose: bool) {
    use agentstudio_gateway_contract::session_commands_ext_wire::ClientTool;
    let mut peer = driver();
    peer.settings_gate = Some(tokio::sync::Notify::new());
    peer.capability_ending = Some("refused");
    *peer.catalog_override.lock().unwrap() = peer.catalog.clone();
    let (mut t, b) = setup_with_backend(peer);
    let clock = Arc::new(ManualLinkClock::new());
    t.clock = clock.clone();
    open(&t).await;
    let target = t.lock().focused.clone().unwrap();
    let mut call = Box::pin(t.change_mode(
        &target,
        ClientTool::SessionSettingsChange {
            target: target.clone(),
            mode: Some("plan".into()),
            model: None,
            effort: None,
        },
    ));
    assert!(futures_util::poll!(&mut call).is_pending());
    if stage != 0 {
        clock.advance(Duration::from_secs(2));
        assert!(futures_util::poll!(&mut call).is_pending());
    }
    match stage {
        2 => {
            assert!(t.stop_mode_wait("ses_demo"));
            assert!(call.await.is_err());
        }
        3 => {
            clock.advance(Duration::from_secs(13));
            assert!(call.await.is_err());
        }
        _ => drop(call),
    }
    assert_eq!(t.mode_wait_line(), Some("Mode not confirmed"));
    let mut submit = Box::pin(t.confirm_prompt_mode("ses_demo", "Claude · Code"));
    assert!(futures_util::poll!(&mut submit).is_pending());
    let mut caps = b.catalog.clone().unwrap();
    caps.current.mode = match report {
        0 => None,
        1 => Some("other".into()),
        2 => Some("plan".into()),
        _ => Some("code".into()),
    };
    *b.catalog_override.lock().unwrap() = (report != 4).then_some(caps);
    b.settings_gate.as_ref().unwrap().notify_one();
    tokio::task::yield_now().await;
    if report == 4 {
        clock.advance(Duration::from_secs(59));
        tokio::task::yield_now().await;
        assert!(futures_util::poll!(&mut submit).is_pending());
        clock.advance(Duration::from_secs(1));
        tokio::task::yield_now().await;
    }
    let std::task::Poll::Ready(result) = futures_util::poll!(&mut submit) else {
        panic!("stuck after report {report}")
    };
    assert_eq!(result.is_ok(), report == 3);
    if matches!(report, 0 | 1 | 4) {
        assert_eq!(t.mode_wait_line(), Some("Mode not known"));
        assert!(result.unwrap_err().contains("Press Enter to send"));
    }
    assert!(b.commands.lock().unwrap().is_empty());
    if choose {
        let (name, id) = if matches!(report, 2 | 4) {
            ("Code", "code")
        } else {
            ("Plan", "plan")
        };
        let mut named = b.catalog.clone().unwrap();
        named.current.mode = Some(id.into());
        *b.catalog_override.lock().unwrap() = Some(named);
        b.settings_gate.as_ref().unwrap().notify_one();
        assert_eq!(
            send(
                &t,
                "session/ses_demo/agent",
                Some(json!({"agent":format!("Claude · {name}")}))
            )
            .await
            .status,
            204
        );
        assert_eq!(
            send(
                &t,
                "session/ses_demo/model",
                Some(json!({"model":{"providerID":"claude","id":"a"}}))
            )
            .await
            .status,
            204
        );
        assert_eq!(t.mode_wait_line(), None);
        assert_eq!(b.tools.lock().unwrap().len(), 2);
        assert_eq!(
            t.lock()
                .selection
                .current
                .as_ref()
                .unwrap()
                .1
                .current
                .mode
                .as_deref(),
            Some(id)
        );
    }
    let _ = send(&t, "session/ses_demo/prompt", Some(json!({"text":"draft"}))).await;
    assert_eq!(b.commands.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn recovery_dropped_at_each_wait() {
    for stage in [0, 1] {
        recovery_history(stage, 2, false).await;
    }
}
#[tokio::test]
async fn recovery_unnamed_or_unlisted() {
    for report in [0, 1] {
        recovery_history(2, report, false).await;
    }
}
#[tokio::test]
async fn recovery_failed_reads_have_a_deadline() {
    recovery_history(3, 4, false).await;
}

#[test]
fn generated_mode_recovery_histories() {
    use agentstudio_test_support::{ReachTracker, campaign_settings};
    use hegel::{Hegel, generators as draw};
    const ENDS: [&str; 11] = [
        "drop",
        "slow drop",
        "escape",
        "timeout",
        "absent",
        "unlisted",
        "changed",
        "same",
        "failed",
        "choose",
        "retry",
    ];
    let mut reach = ReachTracker::new(&ENDS);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    Hegel::new(|case| {
        let stage = case.draw(draw::integers::<u8>().max_value(3));
        let report = case.draw(draw::integers::<u8>().max_value(4));
        let choose = case.draw(draw::integers::<u8>().max_value(1)) == 0;
        runtime.block_on(recovery_history(stage, report, choose));
        reach.mark(ENDS[usize::from(stage)]);
        reach.mark(ENDS[4 + usize::from(report)]);
        reach.mark(if choose { "choose" } else { "retry" });
    })
    .settings(campaign_settings("mode recovery", 128))
    .run();
    reach.assert_all_reached();
}
