use super::*;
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
    if report == 5 {
        caps.current.mode = None;
        caps.can.change_settings = serde_json::from_value(json!({"no":"agentCannot"})).unwrap();
    }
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
    if matches!(report, 0 | 1 | 4 | 5) {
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
        t.pick_mode("ses_demo", &format!("Claude · {name}"));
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
    } else {
        let agent = match report {
            0 | 5 => "Auto",
            1 => "Current mode",
            2 => "Plan",
            _ => "Code",
        };
        assert_eq!(
            send(
                &t,
                "session/ses_demo/agent",
                Some(json!({"agent":format!("Claude · {agent}")}))
            )
            .await
            .status,
            204
        );
        let mut commit = Box::pin(send(
            &t,
            "session/ses_demo/model",
            Some(json!({"model":{"providerID":"claude","id":"a"}})),
        ));
        assert!(
            matches!(futures_util::poll!(&mut commit),std::task::Poll::Ready(r) if r.status==204),
            "plain Enter stalled or refused for {report}"
        );
        assert_eq!(b.tools.lock().unwrap().len(), 1);
    }
    let _ = send(&t, "session/ses_demo/prompt", Some(json!({"text":"draft"}))).await;
    assert_eq!(b.commands.lock().unwrap().len(), 1);
    if !choose && matches!(report, 0 | 1 | 4 | 5) {
        assert_eq!(t.mode_wait_line(), Some("Mode not known"));
    }
}

#[tokio::test]
async fn recovery_dropped_at_each_wait() {
    for stage in [0, 1] {
        recovery_history(stage, 2, false).await;
    }
}
#[tokio::test]
async fn recovery_unnamed_or_unlisted() {
    for report in [0, 1, 5] {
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
