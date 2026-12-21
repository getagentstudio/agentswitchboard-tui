use super::{Arc, Backend, Ordering, event, get, open, send, setup, setup_with_backend};
use futures_util::StreamExt;

#[tokio::test]
async fn second_pane_catches_up_to_the_shared_gateway_switch() {
    let (t, backend) = setup();
    backend.gateway_switch.store(2, Ordering::SeqCst);
    get(&t, "session").await;
    assert_eq!(t.focus("ses_demo").await.unwrap().status, 200);
    assert_eq!(*backend.focus_numbers.lock().unwrap(), [1, 3]);
    assert_eq!(t.lock().focused.as_ref().unwrap().session_id, "ses_demo");
}

#[tokio::test]
async fn focus_catchup_is_bounded_and_does_not_retry_transport_errors() {
    for failed in [true, false] {
        let (t, backend) = setup();
        backend.fail_focus.store(failed, Ordering::SeqCst);
        backend.reject_focus.store(true, Ordering::SeqCst);
        get(&t, "session").await;
        assert_eq!(t.focus("ses_demo").await.unwrap_err().status, 409);
        assert_eq!(
            backend.focus_calls.load(Ordering::SeqCst),
            if failed { 1 } else { 3 }
        );
        assert!(t.lock().focused.is_none());
    }
}

#[tokio::test]
async fn superseded_focus_cannot_retry_over_a_local_switch() {
    let (t, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        release_focus: Some(Default::default()),
        ..Default::default()
    });
    backend.gateway_switch.store(2, Ordering::SeqCst);
    get(&t, "session").await;
    let mut pending = Box::pin(t.focus("ses_demo"));
    assert!(futures_util::poll!(&mut pending).is_pending());
    let other = t.listed("ses_1").unwrap().0;
    t.lock()
        .core
        .apply(agstui_driving_core::DriveEvent::FocusSession {
            target: other.clone(),
        });
    backend.release_focus.as_ref().unwrap().notify_one();
    assert_eq!(pending.await.unwrap_err().status, 409);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(t.lock().core.active_focus(), Some(&other));
}

#[tokio::test]
async fn repeated_session_read_preserves_accepted_focus_until_detach_or_switch() {
    let (transport, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    let focus_state = || {
        let accepted = transport.with_driving_core(
            |core| matches!(core.focus_result(), Some(Ok(result)) if result.accepted),
        );
        (backend.focus_calls.load(Ordering::SeqCst), accepted)
    };
    get(&transport, "session").await;
    assert!(transport.open_session("ses_demo").await);
    let initial = get(&transport, "session/ses_demo").await;
    assert_eq!(focus_state(), (1, true));

    // Hold a redundant RPC open so a transient loss of focus is observable.
    backend.stall_focus.store(true, Ordering::SeqCst);
    let mut reopen = Box::pin(transport.open_session("ses_demo"));
    assert_eq!(
        futures_util::poll!(&mut reopen),
        std::task::Poll::Ready(true)
    );
    let mut duplicate = Box::pin(get(&transport, "session/ses_demo"));
    let response = futures_util::poll!(&mut duplicate);
    assert_eq!(
        focus_state(),
        (1, true),
        "repeat GET must preserve accepted focus"
    );
    assert_eq!(response, std::task::Poll::Ready(initial.clone()));
    backend.stall_focus.store(false, Ordering::SeqCst);

    transport.detach();
    assert_eq!(get(&transport, "session/ses_demo").await, initial);
    assert_eq!(focus_state(), (1, false));
    assert!(transport.open_session("ses_demo").await);
    assert_eq!(focus_state(), (2, true));
    assert!(transport.open_session("ses_1").await);
    assert_eq!(
        get(&transport, "session/ses_1").await["data"]["id"],
        "ses_1"
    );
    assert_eq!(focus_state(), (3, true));
}

#[tokio::test]
async fn background_session_metadata_preserves_focus_approvals_and_attachment() {
    use agstui_driving_core::ApprovalListState;

    let (transport, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    open(&transport).await;
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    get(&transport, "permission/request").await;
    let (target, approvals) = transport.with_driving_core(|core| {
        let target = core.active_focus().unwrap();
        let approvals = core.approvals(target).unwrap();
        assert_eq!(target.session_id, "ses_demo");
        assert!(
            matches!(&approvals.state, ApprovalListState::Ready { items, .. }
            if items.iter().any(|item| item.request_id() == "per_demo"))
        );
        (target.clone(), approvals.clone())
    });
    let attachment = transport.attached.subscribe();
    assert_eq!(
        attachment.borrow().as_ref().map(|(_, id)| id),
        Some(&target)
    );

    let other = get(&transport, "session/ses_1").await;
    assert_eq!(other["data"]["id"], "ses_1");
    assert_eq!(
        backend.focus_calls.load(Ordering::SeqCst),
        1,
        "metadata GET sent session_focus"
    );
    assert!(
        !attachment.has_changed().unwrap(),
        "metadata GET detached the live session"
    );
    assert_eq!(transport.lock().focused.as_ref(), Some(&target));
    transport.with_driving_core(|core| {
        assert_eq!(core.active_focus(), Some(&target));
        assert!(matches!(core.focus_result(), Some(Ok(result)) if result.accepted));
        assert_eq!(core.approvals(&target), Some(&approvals));
    });

    assert!(transport.open_session("ses_demo").await);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    transport.detach();
    assert!(transport.open_session("ses_demo").await);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 2);
    assert!(transport.open_session("ses_1").await);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 3);
    transport.with_driving_core(|core| {
        assert_eq!(core.active_focus().unwrap().session_id, "ses_1");
        assert!(matches!(core.focus_result(), Some(Ok(result)) if result.accepted));
    });
}

#[tokio::test]
async fn screen_listener_reads_settled_focus_and_approvals_after_unlock() {
    use agstui_driving_core::ApprovalListState;

    let (transport, _) = setup();
    let client = transport.clone();
    get(&client, "session").await;
    let screen = Arc::downgrade(&transport.screen);
    let (send, changes) = std::sync::mpsc::channel();
    transport.set_on_change(Arc::new(move || {
        let screen = screen.upgrade().unwrap();
        let state = screen.try_lock().expect("listener ran with screen locked");
        let target = state.focused.as_ref().unwrap();
        assert_eq!(state.core.active_focus(), Some(target));
        assert!(matches!(state.core.focus_result(), Some(Ok(r)) if r.accepted));
        let approvals = state.core.approvals(target).map(|slot| slot.state.clone());
        send.send((target.session_id.clone(), approvals)).unwrap();
    }));

    assert!(client.open_session("ses_demo").await);
    assert_eq!(
        changes.try_recv().expect("missing focus wake"),
        ("ses_demo".into(), None)
    );
    get(&client, "permission/request").await;
    let (id, approvals) = changes.try_recv().expect("missing approvals wake");
    assert_eq!(id, "ses_demo");
    assert!(
        matches!(approvals, Some(ApprovalListState::Ready { items, .. })
        if items.iter().any(|item| item.request_id() == "per_demo"))
    );
}

#[tokio::test]
async fn lagged_listener_keeps_the_same_gateway_observation() {
    use agentstudio_gateway_contract::observation_records::{
        Cursor, OrderedRecord, SessionObservation, TranscriptEvent,
    };
    use futures_util::stream;
    use tokio::sync::mpsc;

    let (updates, receiver) = mpsc::channel(1);
    let observation = stream::unfold(receiver, |mut rx| async move {
        rx.recv().await.map(|item| (Ok(item), rx))
    });
    let (transport, _) = setup_with_backend(Backend {
        extra_sessions: 69,
        observation: std::sync::Mutex::new(Some(observation.boxed())),
        ..Default::default()
    });
    let turn = |sequence| SessionObservation::Live {
        cursor: Cursor { epoch: 9, sequence },
        record: OrderedRecord {
            sequence,
            event: TranscriptEvent::TurnStarted {
                turn_id: format!("turn-{sequence}"),
                input_id: format!("input-{sequence}"),
            },
        },
    };
    open(&transport).await;
    let mut events = send(&transport, "event", None).await;
    event(&mut events, "server.connected").await;
    updates.try_send(turn(1)).unwrap();
    assert_eq!(
        event(&mut events, "switchboard.turn.changed").await["data"]["turnID"],
        "turn-1"
    );

    // Leave the receiver idle through the 70-row refresh and one later event.
    let list = get(&transport, "session").await;
    assert_eq!(list["data"].as_array().unwrap().len(), 70);
    get(&transport, "permission/request").await;
    let lag = event(&mut events, "switchboard.events.lagged").await;
    assert_eq!(lag["data"]["skipped"], 7);
    for index in 7..70 {
        let created = event(&mut events, "session.created").await;
        assert_eq!(created["data"]["sessionID"], format!("ses_{index}"));
    }
    assert_eq!(
        event(&mut events, "permission.asked").await["data"]["id"],
        "per_demo"
    );

    // Only the original observation owns this receiver. A reconnect cannot pass.
    updates.try_send(turn(2)).unwrap();
    assert_eq!(
        event(&mut events, "switchboard.turn.changed").await["data"]["turnID"],
        "turn-2"
    );
    assert!(!updates.is_closed());
    drop(events);
    assert!(updates.is_closed());
}

#[tokio::test]
async fn unfocused_message_read_preserves_focus_approvals_and_attachment() {
    use agstui_driving_core::ApprovalListState;

    let (transport, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        ..Default::default()
    });
    open(&transport).await;
    get(&transport, "permission/request").await;
    let (target, approvals) = transport.with_driving_core(|core| {
        let target = core.active_focus().unwrap();
        let approvals = core.approvals(target).unwrap();
        assert_eq!(target.session_id, "ses_demo");
        assert!(
            matches!(&approvals.state, ApprovalListState::Ready { items, .. }
            if items.iter().any(|item| item.request_id() == "per_demo"))
        );
        (target.clone(), approvals.clone())
    });
    let attachment = transport.attached.subscribe();
    assert_eq!(
        attachment.borrow().as_ref().map(|(_, id)| id),
        Some(&target)
    );

    for path in ["session/ses_1/message", "session/unknown/message"] {
        let response = send(&transport, path, None).await;
        assert_eq!(response.status, 409, "{path}");
        let body: serde_json::Value =
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(body["error"], "session is not focused");
        assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
        assert!(!attachment.has_changed().unwrap());
        assert_eq!(transport.lock().focused.as_ref(), Some(&target));
        transport.with_driving_core(|core| {
            assert_eq!(core.active_focus(), Some(&target));
            assert!(matches!(core.focus_result(), Some(Ok(result)) if result.accepted));
            assert_eq!(core.approvals(&target), Some(&approvals));
        });
    }
}

#[tokio::test]
async fn only_a_currently_offered_option_reaches_the_gateway() {
    use agentstudio_gateway_contract::local_approval_wire::GatewayApprovalAnswer::Approval;
    use agstui_driving_core::DecisionKey;
    let (transport, backend) = setup();
    open(&transport).await;
    get(&transport, "permission/request").await;
    let key = DecisionKey {
        target: transport.with_driving_core(|core| core.active_focus().unwrap().clone()),
        request_id: "per_demo".into(),
    };
    for option_id in [0, 3, 17] {
        assert_eq!(
            transport
                .submit_answer(key.clone(), Approval { option_id }, None)
                .await,
            None
        );
    }
    assert!(backend.answers.lock().unwrap().is_empty());
    assert!(transport.with_driving_core(|core| core.pending_decisions().is_empty()));
    assert!(
        transport
            .submit_answer(key, Approval { option_id: 4 }, None)
            .await
            .is_some()
    );
    assert_eq!(backend.answers.lock().unwrap().len(), 1);
}
