use super::{
    Arc, Cursor, Duration, EndReason, Event, ManualLinkClock, StreamExt, open, setup, stream,
};

#[tokio::test]
async fn short_lived_returns_do_not_reset_the_retry_delay() {
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(transport.follow_sessions(updates));
    *backend.observation.lock().unwrap() =
        Some(stream::iter([Ok(Event::Ended(EndReason::Lost))]).boxed());
    assert!(futures_util::poll!(&mut task).is_pending());
    for seconds in [1, 2, 4, 8, 16, 30, 30] {
        let (send, receive) = tokio::sync::mpsc::unbounded_channel();
        let follow = stream::unfold(receive, |mut receive| async move {
            receive.recv().await.map(|e| (Ok(e), receive))
        });
        *backend.observation.lock().unwrap() = Some(follow.boxed());
        send.send(Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        }))
        .unwrap();
        clock.advance(Duration::from_millis(seconds * 1000 - 1));
        assert!(futures_util::poll!(&mut task).is_pending());
        assert!(
            backend.observation.lock().unwrap().is_some(),
            "dial before {seconds} seconds"
        );
        clock.advance(Duration::from_millis(1));
        assert!(futures_util::poll!(&mut task).is_pending());
        assert!(transport.connection().live());
        send.send(Event::Ended(EndReason::Lost)).unwrap();
        assert!(futures_util::poll!(&mut task).is_pending());
        assert!(!transport.connection().live());
    }
}

#[tokio::test]
async fn stop_renews_without_a_clock_tick_then_a_second_drop_backs_off() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let lost = Arc::new(AtomicBool::new(false));
    let observed = lost.clone();
    let client = transport.clone();
    transport.set_on_change(Arc::new(move || {
        if matches!(
            client.connection(),
            agstui_driving_core::ChatConnection::Lost { .. }
        ) {
            observed.store(true, Ordering::SeqCst);
        }
    }));
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(transport.follow_sessions(updates));
    let stream = || {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let events = stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|e| (Ok(e), rx)) },
        );
        tx.send(Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        }))
        .unwrap();
        *backend.observation.lock().unwrap() = Some(events.boxed());
        tx
    };
    let first = stream();
    assert!(futures_util::poll!(&mut task).is_pending());
    let renewed = stream();
    let before = backend.page_calls.load(Ordering::SeqCst);
    first.send(Event::Ended(EndReason::Stop)).unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(backend.observation.lock().unwrap().is_none());
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), before + 1);
    assert!(transport.connection().live() && !lost.load(Ordering::SeqCst));
    renewed.send(Event::Ended(EndReason::Stop)).unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(lost.load(Ordering::SeqCst));
    let _third = stream();
    clock.advance(Duration::from_millis(999));
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(backend.observation.lock().unwrap().is_some());
    clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(transport.connection().live());
    transport.set_on_change(Arc::new(|| {}));
}

#[tokio::test]
async fn a_stalled_renewal_becomes_lost_at_two_seconds() {
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(transport.follow_sessions(updates));
    let (send, stop) = tokio::sync::oneshot::channel();
    *backend.observation.lock().unwrap() = Some(
        stream::iter([Ok(Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        }))])
        .chain(stream::once(async move {
            stop.await.unwrap();
            Ok(Event::Ended(EndReason::Stop))
        }))
        .boxed(),
    );
    assert!(futures_util::poll!(&mut task).is_pending());
    backend
        .hold_dial
        .store(true, std::sync::atomic::Ordering::SeqCst);
    send.send(()).unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    clock.advance(Duration::from_millis(1999));
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(matches!(
        transport.connection(),
        agstui_driving_core::ChatConnection::Returning { .. }
    ));
    clock.advance(Duration::from_millis(1));
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(matches!(
        transport.connection(),
        agstui_driving_core::ChatConnection::Lost { .. }
    ));
}

#[tokio::test]
async fn account_renewal_keeps_pending_switch() {
    use agentstudio_gateway_contract::{
        observation_records::{OrderedRecord, TranscriptEvent},
        session_commands_ext_wire::{
            AccountStateChangedPayload, AccountSwitchPhase, SessionAccountSwitchState as View,
        },
    };
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    open(&transport).await;
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(transport.follow_sessions(updates));
    let feed = || {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let events = stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|e| (Ok(e), rx)) },
        );
        tx.send(Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        }))
        .unwrap();
        *backend.observation.lock().unwrap() = Some(events.boxed());
        tx
    };
    let first = feed();
    assert!(futures_util::poll!(&mut task).is_pending());
    let view = View::Switching {
        switch_id: "switch".into(),
        target_profile_id: "green".into(),
        phase: AccountSwitchPhase::PendingAtTurnEnd,
    };
    first
        .send(Event::Live {
            cursor: Cursor {
                epoch: 10,
                sequence: 2,
            },
            record: OrderedRecord {
                sequence: 2,
                event: TranscriptEvent::AccountStateChanged {
                    payload: Box::new(AccountStateChangedPayload {
                        current_profile_id: Some("blue".into()),
                        current_label: Some("Demo blue".into()),
                        switch_state: view.clone(),
                        terminal_outcome: None,
                    }),
                },
            },
        })
        .unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    assert_eq!(
        transport.account_switch_state("ses_demo"),
        view,
        "before renewal"
    );
    let _renewed = feed();
    first.send(Event::Ended(EndReason::Stop)).unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(transport.connection().live());
    assert_eq!(
        transport.account_switch_state("ses_demo"),
        view,
        "after renewal"
    );
}

#[derive(Clone, Copy)]
enum Gap {
    Queued,
    PriorLabel,
    Rollback,
    Pending,
    Idle,
    Race,
    Reopen,
    ReopenRace,
}
async fn gap(reason: EndReason, case: Gap) {
    use agentstudio_gateway_contract::session_commands_ext_wire::{
        AccountSwitchTiming, ClientTool,
    };
    use agentstudio_gateway_contract::{
        observation_records::{OrderedRecord, TranscriptEvent},
        session_commands_ext_wire::{
            AccountStateChangedPayload, AccountSwitchPhase, SessionAccountSwitchState as View,
        },
    };
    let caps = |label: &str| {
        serde_json::from_value::<agentstudio_gateway_contract::session_commands_ext_wire::SessionCapabilities>(serde_json::json!({"currentAccountLabel":label,"accountSwitchSupported":true,"agentProgram":"codex","state":"loaded","current":{},"models":[],"modes":[],"skills":[],"commands":[],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"no":"noCatalogue"},"fork":{"yes":true},"findFiles":{"yes":true},"attach":{"no":"agentCannot"},"compact":{"yes":true}}})).unwrap()
    };
    let (mut transport, backend) = setup();
    let clock = Arc::new(ManualLinkClock::new());
    transport.clock = clock.clone();
    *backend.catalog_override.lock().unwrap() = Some(caps("Demo blue"));
    open(&transport).await;
    let mut updates = transport.attached.subscribe();
    updates.mark_changed();
    let mut task = std::pin::pin!(transport.follow_sessions(updates));
    let feed = || {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let events = stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|e| (Ok(e), rx)) },
        );
        tx.send(Event::SnapshotEnd(Cursor {
            epoch: 10,
            sequence: 1,
        }))
        .unwrap();
        *backend.observation.lock().unwrap() = Some(events.boxed());
        tx
    };
    let initial = match case {
        Gap::Rollback => View::RollbackPending {
            switch_id: "switch".into(),
            request_id: "01938a3e-7c2d-7a11-8b22-334455667743".into(),
            from_profile_id: "blue".into(),
            to_profile_id: "green".into(),
            timing: AccountSwitchTiming::AtTurnEnd,
            reason: "busy".into(),
        },
        Gap::Idle => View::Idle,
        _ => View::Switching {
            switch_id: "switch".into(),
            target_profile_id: "green".into(),
            phase: AccountSwitchPhase::PendingAtTurnEnd,
        },
    };
    let expected = if matches!(case, Gap::Pending) {
        initial.clone()
    } else {
        View::Idle
    };
    let label = if matches!(case, Gap::Pending | Gap::Rollback) {
        "Demo blue"
    } else {
        "Demo green"
    };
    *backend.account_options.lock().unwrap() = Some(
        serde_json::json!({"routingMode":"proxyV1Affinity","currentProfileId":if label=="Demo green"{"green"}else{"blue"},"currentLabel":label,"switchState":expected,"accounts":[],"turnActive":false,"turnStalledOnQuota":false,"canSwitchInPlace":true,"requiresSingleChatMove":false,"supportedTimings":["atTurnEnd"]}),
    );
    let manual = matches!(case, Gap::Reopen | Gap::ReopenRace);
    if manual {
        backend.account_options.lock().unwrap().take();
    }
    let first = feed();
    assert!(futures_util::poll!(&mut task).is_pending());
    // The shape the Router sends: progress events carry the source profile and no label.
    first
        .send(Event::Live {
            cursor: Cursor {
                epoch: 10,
                sequence: 2,
            },
            record: OrderedRecord {
                sequence: 2,
                event: TranscriptEvent::AccountStateChanged {
                    payload: Box::new(AccountStateChangedPayload {
                        current_profile_id: Some("blue".into()),
                        current_label: matches!(case, Gap::PriorLabel | Gap::Idle)
                            .then(|| "Demo blue".into()),
                        switch_state: initial.clone(),
                        terminal_outcome: None,
                    }),
                },
            },
        })
        .unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(transport.account_switch_state("ses_demo"), initial);
    // The new stream has no account history. Only a fresh read can confirm the old state.
    *backend.catalog_override.lock().unwrap() = Some(caps(label));
    let gate = Arc::new(tokio::sync::Notify::new());
    if matches!(case, Gap::Race) {
        *backend.hold_options.lock().unwrap() = Some(gate.clone());
    }
    let next = feed();
    first.send(Event::Ended(reason)).unwrap();
    assert!(futures_util::poll!(&mut task).is_pending());
    if reason == EndReason::Lost {
        clock.advance(Duration::from_secs(600));
        assert!(futures_util::poll!(&mut task).is_pending());
    }
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(futures_util::poll!(&mut task).is_pending());
    assert!(transport.connection().live());
    let fresh = transport
        .lock()
        .selection
        .current
        .as_ref()
        .and_then(|(_, c)| c.current_account_label.clone());
    let reads = backend
        .tools
        .lock()
        .unwrap()
        .iter()
        .filter(|tool| matches!(tool, ClientTool::SessionAccountOptions { .. }))
        .count();

    if manual {
        use agstui_driving_core::account_switch_machine::AccountReply;
        assert_eq!(reads, 1);
        assert!(matches!(
            transport
                .lock()
                .attachment
                .as_ref()
                .unwrap()
                .return_options
                .get(),
            Some(AccountReply::Uncertain)
        ));
        assert_eq!(transport.account_switch_state("ses_demo"), initial);
        *backend.account_options.lock().unwrap() = Some(serde_json::json!({
            "routingMode":"proxyV1Affinity","currentProfileId":"progress","currentLabel":"Demo progress",
            "switchState":{"kind":"idle"},"accounts":[],"turnActive":false,"turnStalledOnQuota":false,
            "canSwitchInPlace":true,"requiresSingleChatMove":false,"supportedTimings":["atTurnEnd"]
        }));
        if matches!(case, Gap::ReopenRace) {
            *backend.hold_options.lock().unwrap() = Some(gate.clone());
            let mut older = std::pin::pin!(transport.account_options("ses_demo"));
            assert!(futures_util::poll!(&mut older).is_pending());
            let newer = View::Switching {
                switch_id: "new".into(),
                target_profile_id: "red".into(),
                phase: AccountSwitchPhase::Moving,
            };
            next.send(Event::Live {
                cursor: Cursor {
                    epoch: 10,
                    sequence: 2,
                },
                record: OrderedRecord {
                    sequence: 2,
                    event: TranscriptEvent::AccountStateChanged {
                        payload: Box::new(AccountStateChangedPayload {
                            current_profile_id: Some("blue".into()),
                            current_label: Some("Newer".into()),
                            switch_state: newer.clone(),
                            terminal_outcome: None,
                        }),
                    },
                },
            })
            .unwrap();
            assert!(futures_util::poll!(&mut task).is_pending());
            gate.notify_one();
            assert!(
                matches!(older.await,AccountReply::Answer(options) if options.switch_state==View::Idle)
            );
            assert_eq!(transport.account_switch_state("ses_demo"), newer);
            assert_eq!(
                transport.current_account_label("ses_demo").as_deref(),
                Some("Newer")
            );
        }
        // A read begun after the latest event can now settle the composer.
        let wake = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let changed = wake.clone();
        transport.set_on_change(Arc::new(move || {
            changed.store(true, std::sync::atomic::Ordering::SeqCst)
        }));
        assert!(
            matches!(transport.account_options("ses_demo").await,AccountReply::Answer(options) if options.switch_state==View::Idle)
        );
        assert_eq!(transport.account_switch_state("ses_demo"), View::Idle);
        assert_eq!(
            transport.current_account_label("ses_demo").as_deref(),
            Some("Demo progress")
        );
        let event = transport.account_event("ses_demo").unwrap();
        assert_eq!(event.current_profile_id.as_deref(), Some("progress"));
        assert!(event.terminal_outcome.is_none());
        assert!(wake.load(std::sync::atomic::Ordering::SeqCst));
        return;
    }
    if matches!(case, Gap::Race) {
        assert_eq!(reads, 1);
        assert!(backend.hold_options.lock().unwrap().is_none());
        let newer = View::Switching {
            switch_id: "new".into(),
            target_profile_id: "red".into(),
            phase: AccountSwitchPhase::Moving,
        };
        next.send(Event::Live {
            cursor: Cursor {
                epoch: 10,
                sequence: 2,
            },
            record: OrderedRecord {
                sequence: 2,
                event: TranscriptEvent::AccountStateChanged {
                    payload: Box::new(AccountStateChangedPayload {
                        current_profile_id: Some("blue".into()),
                        current_label: Some("Newer".into()),
                        switch_state: newer.clone(),
                        terminal_outcome: None,
                    }),
                },
            },
        })
        .unwrap();
        assert!(futures_util::poll!(&mut task).is_pending());
        gate.notify_one();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(transport.account_switch_state("ses_demo"), newer);
        assert_eq!(
            transport.current_account_label("ses_demo").as_deref(),
            Some("Newer")
        );
        return;
    }
    assert_eq!(
        fresh.as_deref(),
        Some(label),
        "the reconnect re-read the Router"
    );
    assert_eq!(
        transport.current_account_label("ses_demo").as_deref(),
        Some(label),
        "old account still shown"
    );
    assert_eq!(
        transport.account_switch_state("ses_demo"),
        expected,
        "unconfirmed switch after return"
    );
    assert_eq!(reads, usize::from(initial != View::Idle));
}
#[tokio::test]
async fn account_gap_queued_lost() {
    gap(EndReason::Lost, Gap::Queued).await;
}
#[tokio::test]
async fn account_gap_queued_stop() {
    gap(EndReason::Stop, Gap::Queued).await;
}
#[tokio::test]
async fn account_gap_prior_label_lost() {
    gap(EndReason::Lost, Gap::PriorLabel).await;
}
#[tokio::test]
async fn account_gap_prior_label_stop() {
    gap(EndReason::Stop, Gap::PriorLabel).await;
}
#[tokio::test]
async fn account_gap_rollback_lost() {
    gap(EndReason::Lost, Gap::Rollback).await;
}
#[tokio::test]
async fn account_gap_rollback_stop() {
    gap(EndReason::Stop, Gap::Rollback).await;
}
#[tokio::test]
async fn account_gap_pending_lost() {
    gap(EndReason::Lost, Gap::Pending).await;
}
#[tokio::test]
async fn account_gap_pending_stop() {
    gap(EndReason::Stop, Gap::Pending).await;
}
#[tokio::test]
async fn account_gap_idle_lost() {
    gap(EndReason::Lost, Gap::Idle).await;
}
#[tokio::test]
async fn account_gap_idle_stop() {
    gap(EndReason::Stop, Gap::Idle).await;
}
#[tokio::test]
async fn account_gap_newer_event_wins() {
    gap(EndReason::Stop, Gap::Race).await;
}
#[tokio::test]
async fn account_reopen_confirms_after_failed_return_read() {
    gap(EndReason::Lost, Gap::Reopen).await;
}
#[tokio::test]
async fn account_reopen_newer_event_wins_until_a_fresh_read() {
    gap(EndReason::Stop, Gap::ReopenRace).await;
}
