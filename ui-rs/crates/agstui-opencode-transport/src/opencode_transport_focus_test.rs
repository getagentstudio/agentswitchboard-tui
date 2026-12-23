use super::{Arc, Backend, Ordering, event, get, open, send, setup, setup_with_backend};
use adapter_api::generated::{PermissionReply, V2Event};
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideReply, GatewayApprovalAnswer, GatewayFieldAnswer, GatewayFieldValue,
    GatewayQuestionAnswer,
};
use agstui_driving_core::DecisionKey;
use futures_util::{FutureExt, StreamExt};

#[tokio::test]
async fn foreground_reads_wait_for_explicit_focus_without_redirecting_background_reads() {
    let (transport, backend) = setup_with_backend(Backend {
        extra_sessions: 1,
        release_focus: Some(Default::default()),
        ..Default::default()
    });
    get(&transport, "session").await;
    let navigation = transport.begin_focus_navigation("ses_1");
    let mut page = Box::pin(send(&transport, "session/ses_1/message", None));
    assert!(
        futures_util::poll!(&mut page).is_pending(),
        "page outran focus"
    );
    let mut metadata = Box::pin(send(&transport, "session/ses_1", None));
    assert!(futures_util::poll!(&mut metadata).is_pending());
    let mut focus = Box::pin(transport.open_session_with_navigation("ses_1", navigation));
    assert!(futures_util::poll!(&mut focus).is_pending());
    assert!(futures_util::poll!(&mut page).is_pending());
    assert!(futures_util::poll!(&mut metadata).is_pending());
    let background = send(&transport, "session/ses_demo/message", None)
        .now_or_never()
        .expect("an unrelated read cannot wait for focus");
    assert_eq!(background.status, 409);
    let background_metadata = send(&transport, "session/ses_demo", None)
        .now_or_never()
        .expect("already listed background metadata does not need foreground focus");
    assert_eq!(background_metadata.status, 200);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 0);
    backend.release_focus.as_ref().unwrap().notify_one();
    assert!(focus.await);
    assert_eq!(page.now_or_never().unwrap().status, 200);
    assert_eq!(metadata.now_or_never().unwrap().status, 200);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        transport.lock().focused.as_ref().unwrap().session_id,
        "ses_1"
    );
}

#[tokio::test]
async fn metadata_waits_for_a_refresh_to_publish_the_session_list() {
    use agstui_driving_core::{DriveEffect, DriveEvent};
    let (transport, backend) = setup();
    get(&transport, "session").await;
    let refresh = transport.session_navigation.lock().await;
    let Some(DriveEffect::ListSessions {
        generation,
        arguments,
        ..
    }) = transport
        .lock()
        .core
        .apply(DriveEvent::RequestSessionList {
            arguments: transport.list_arguments(),
            now_ms: 0,
        })
        .pop()
    else {
        panic!("no list request")
    };
    let mut metadata = Box::pin(send(&transport, "session/ses_demo", None));
    assert!(futures_util::poll!(&mut metadata).is_pending());
    let reply = transport.backend().list_sessions(arguments).await.unwrap();
    transport
        .lock()
        .core
        .apply(DriveEvent::SessionListAnswered {
            generation,
            reply: Ok(reply),
        });
    drop(refresh);
    assert_eq!(metadata.now_or_never().unwrap().status, 200);
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn superseded_navigation_cannot_clear_a_newer_attempt_and_cancellation_wakes_readers() {
    let (transport, backend) = setup();
    get(&transport, "session").await;
    let old = transport.begin_focus_navigation("ses_demo");
    let current = transport.begin_focus_navigation("ses_demo");
    let mut page = Box::pin(send(&transport, "session/ses_demo/message", None));
    assert!(futures_util::poll!(&mut page).is_pending());
    assert!(
        !transport
            .open_session_with_navigation("ses_demo", old)
            .await
    );
    assert!(futures_util::poll!(&mut page).is_pending());
    assert_eq!(backend.focus_calls.load(Ordering::SeqCst), 0);
    backend.stall_focus.store(true, Ordering::SeqCst);
    let mut opening = Box::pin(transport.open_session_with_navigation("ses_demo", current));
    assert!(futures_util::poll!(&mut opening).is_pending());
    drop(opening);
    assert_eq!(page.now_or_never().unwrap().status, 409);
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn failed_focus_releases_waiting_reads_without_attaching() {
    let (transport, backend) = setup();
    get(&transport, "session").await;
    backend.fail_focus.store(true, Ordering::SeqCst);
    let navigation = transport.begin_focus_navigation("ses_demo");
    let mut page = Box::pin(send(&transport, "session/ses_demo/message", None));
    assert!(futures_util::poll!(&mut page).is_pending());
    assert!(
        !transport
            .open_session_with_navigation("ses_demo", navigation)
            .await
    );
    assert_eq!(page.now_or_never().unwrap().status, 409);
    assert!(transport.lock().attachment.is_none());
    assert_eq!(backend.page_calls.load(Ordering::SeqCst), 0);
}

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
    assert_eq!(
        get(&client, "permission/request").await["data"],
        serde_json::json!([])
    );
    get(&client, "session/ses_demo/message").await;
    while changes.try_recv().is_ok() {}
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
    event(&mut events, "session.execution.started").await;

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

async fn plugin_decision_events(
    reply: ApprovalDecideReply,
    question: GatewayQuestionAnswer,
) -> Vec<V2Event> {
    let (transport, backend) = setup_with_backend(Backend {
        decision_reply: Some(reply.clone()),
        observation: std::sync::Mutex::new(Some(futures_util::stream::pending().boxed())),
        ..Default::default()
    });
    open(&transport).await;
    get(&transport, "permission/request").await;
    get(&transport, "form").await;
    let response = send(&transport, "event", None).await;
    let mut events = Box::pin(adapter_api::sse::events::<V2Event, _, _>(
        response.body,
        || {},
    ));
    assert!(matches!(
        events.next().await,
        Some(Ok(V2Event::ServerConnected(_)))
    ));
    let target = transport.with_driving_core(|core| core.active_focus().unwrap().clone());
    let mut received = Vec::new();
    for (request_id, answer) in [
        ("per_demo", GatewayApprovalAnswer::Approval { option_id: 4 }),
        (
            "frm_demo",
            GatewayApprovalAnswer::Question { answer: question },
        ),
    ] {
        let key = DecisionKey {
            target: target.clone(),
            request_id: request_id.into(),
        };
        let outcome = transport.submit_answer(key, answer, None).await;
        assert_eq!(outcome.as_ref(), Some(&reply));
        if matches!(reply, ApprovalDecideReply::AlreadyDecided { .. }) {
            transport.with_driving_core(|core| {
                let slot = core.approvals(&target).unwrap();
                assert!(slot.terminally_decided.contains(request_id));
                assert!(
                    slot.fresh_items()
                        .unwrap()
                        .iter()
                        .all(|item| item.request_id() != request_id)
                );
            });
        }
        // Emission is synchronous with the decision. A missing event must not hang the test.
        if let Some(frame) = events.next().now_or_never() {
            received.push(frame.expect("SSE stream closed").expect("invalid V2 event"));
        }
        assert!(events.next().now_or_never().is_none(), "duplicate event");
    }
    assert_eq!(backend.answers.lock().unwrap().len(), 2);
    received
}

fn release_name_answer() -> GatewayQuestionAnswer {
    GatewayQuestionAnswer::Answered {
        fields: vec![GatewayFieldAnswer {
            field_id: 2,
            value: GatewayFieldValue::Text {
                value: "v1.0".into(),
            },
        }],
    }
}

#[tokio::test]
async fn plugin_decisions_clear_the_matching_opencode_permission_and_form() {
    let events =
        plugin_decision_events(ApprovalDecideReply::SavedDecision {}, release_name_answer()).await;
    let [
        V2Event::PermissionReplied(permission),
        V2Event::FormReplied(form),
    ] = events.as_slice()
    else {
        panic!("expected permission and form replies, got {events:?}");
    };
    assert_eq!(permission.data.session_id.as_str(), "ses_demo");
    assert_eq!(permission.data.request_id.as_str(), "per_demo");
    assert_eq!(permission.data.reply, PermissionReply::Once);
    assert_eq!(form.data.session_id, "ses_demo");
    assert_eq!(form.data.id.as_str(), "frm_demo");
    assert!(form.data.answer.is_empty());
}

#[tokio::test]
async fn another_clients_decline_never_publishes_our_allow_or_form_answer() {
    for question in [release_name_answer(), GatewayQuestionAnswer::Declined {}] {
        let reply = ApprovalDecideReply::AlreadyDecided {
            reason: "declined elsewhere".into(),
        };
        let events = plugin_decision_events(reply, question).await;
        assert!(events.is_empty(), "fabricated local responses: {events:?}");
    }
}

#[tokio::test]
async fn declining_a_question_cancels_the_matching_opencode_form() {
    let events = plugin_decision_events(
        ApprovalDecideReply::SavedDecision {},
        GatewayQuestionAnswer::Declined {},
    )
    .await;
    let [V2Event::PermissionReplied(_), V2Event::FormCancelled(form)] = events.as_slice() else {
        panic!("expected form cancellation, got {events:?}");
    };
    assert_eq!(form.data.session_id, "ses_demo");
    assert_eq!(form.data.id.as_str(), "frm_demo");
}

#[tokio::test]
async fn unavailable_and_invalid_plugin_decisions_leave_both_requests_open() {
    for reply in [
        ApprovalDecideReply::Unavailable {
            reason: "offline".into(),
        },
        ApprovalDecideReply::Invalid {
            reason: "invalid answer".into(),
        },
    ] {
        let events = plugin_decision_events(reply, release_name_answer()).await;
        assert!(events.is_empty(), "unexpected decision events {events:?}");
    }
}
