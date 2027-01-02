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
