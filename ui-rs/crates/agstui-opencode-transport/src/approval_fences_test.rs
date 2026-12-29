use super::{get, open, send, setup};
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, GatewayApprovalAnswer},
    observation_records::{Cursor, EndReason, GapReason, SessionObservation},
};
use agstui_driving_core::{DecisionKey, DriveEvent};
use serde_json::json;

#[tokio::test]
async fn a_host_reread_cannot_swallow_enter_on_a_confirmed_question() {
    for path in ["permission/request", "form"] {
        let (client, backend) = setup();
        open(&client).await;
        let question = serde_json::from_value(json!({
            "kind":"providerQuestion","requestId":"frm_demo","prompt":"Name?",
            "fields":[{"kind":"text","fieldId":2,"label":"Name","required":true}]
        }))
        .unwrap();
        backend.approval_replies.lock().unwrap().push_back(Some(
            agentstudio_gateway_contract::local_approval_wire::SessionApprovalsReply::Ready {
                items: vec![question],
            },
        ));
        assert_eq!(get(&client, "form").await["data"][0]["id"], "frm_demo");
        let hold = std::sync::Arc::new(tokio::sync::Notify::new());
        *backend.hold_next_list.lock().unwrap() = Some(hold.clone());
        let mut reread = Box::pin(send(&client, path, None));
        assert!(futures_util::poll!(&mut reread).is_pending());
        let reply = send(
            &client,
            "session/ses_demo/form/frm_demo/reply",
            Some(json!({"answer":{"2":"Maple"}})),
        )
        .await;
        assert_eq!(reply.status, 204, "{path}");
        hold.notify_one();
        assert_eq!(reread.await.status, 200);
        assert_eq!(backend.answers.lock().unwrap().len(), 1);
        client.with_driving_core(|core| {
            let slot = core.approvals(core.active_focus().unwrap()).unwrap();
            assert!(
                slot.fresh_items()
                    .unwrap()
                    .iter()
                    .all(|row| row.request_id() != "frm_demo")
            );
        });
    }
}

#[tokio::test]
async fn fenced_and_revoked_reads_do_not_list_or_publish_offers() {
    use std::sync::atomic::Ordering;
    for (ending, status) in [(EndReason::Lost, 200), (EndReason::NotAdmitted, 403)] {
        let (transport, backend) = setup();
        open(&transport).await;
        let mut events = transport.events.subscribe();
        {
            let mut state = transport.lock();
            let generation = state.generation;
            state
                .attachment
                .as_mut()
                .unwrap()
                .projection
                .apply_observation(generation, SessionObservation::Ended(ending))
                .unwrap();
        }
        for route in ["permission/request", "form"] {
            let response = send(&transport, route, None).await;
            assert_eq!(response.status, status);
            let body: serde_json::Value =
                serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            if status == 403 {
                assert_eq!(body, json!({"error":"revoked"}));
            } else {
                assert_eq!(
                    body,
                    json!({"location":{"directory":crate::UNREPORTED_FOLDER},"data":[]})
                );
            }
        }
        assert_eq!(backend.approval_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn duplicate_request_ids_are_refused_before_deciding() {
    use agentstudio_gateway_contract::local_approval_wire::SessionApprovalsReply;
    use agstui_driving_core::{ApprovalListState, DriveEffect};
    let (transport, backend) = setup();
    open(&transport).await;
    get(&transport, "permission/request").await;
    {
        let mut state = transport.lock();
        let target = state.focused.clone().unwrap();
        let ApprovalListState::Ready { items, .. } = &state.core.approvals(&target).unwrap().state
        else {
            panic!()
        };
        let item = items
            .iter()
            .find(|a| a.request_id() == "frm_demo")
            .unwrap()
            .clone();
        let Some(DriveEffect::ListApprovals { generation, .. }) = state
            .core
            .apply(DriveEvent::RefreshApprovals {
                target: target.clone(),
            })
            .pop()
        else {
            panic!()
        };
        state.core.apply(DriveEvent::ApprovalsAnswered {
            target,
            generation,
            reply: SessionApprovalsReply::Ready {
                items: vec![item.clone(), item],
            },
        });
    }
    let response = send(
        &transport,
        "session/ses_demo/form/frm_demo/reply",
        Some(json!({"answer":{"2":"test"}})),
    )
    .await;
    assert_eq!(response.status, 409);
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"message":"Refresh to identify this question."})
    );
    assert!(backend.answers.lock().unwrap().is_empty());
    assert!(transport.with_driving_core(|core| core.pending_decisions().is_empty()));
}

#[tokio::test]
async fn revocation_during_a_list_call_suppresses_its_results() {
    let (transport, backend) = super::setup_with_backend(super::Backend {
        first_approval_release: Some(Default::default()),
        ..Default::default()
    });
    open(&transport).await;
    let mut events = transport.events.subscribe();
    let mut pending = Box::pin(send(&transport, "permission/request", None));
    assert!(futures_util::poll!(&mut pending).is_pending());
    {
        let mut state = transport.lock();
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
    }
    backend
        .first_approval_release
        .as_ref()
        .unwrap()
        .notify_one();
    assert_eq!(pending.await.status, 403);
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn both_decision_routes_require_current_approvals_and_an_observed_transcript() {
    let ended = SessionObservation::Ended;
    for (observation, status) in [
        (Some(ended(EndReason::Lost)), 409),
        (Some(ended(EndReason::Cancelled)), 409),
        (Some(ended(EndReason::Closed)), 409),
        (Some(ended(EndReason::Stop)), 409),
        (Some(ended(EndReason::NotAdmitted)), 401),
        (Some(ended(EndReason::Completed)), 204),
        (Some(ended(EndReason::Continue)), 204),
        (Some(ended(EndReason::StartAgain)), 409),
        (
            Some(SessionObservation::Gap {
                cursor: Cursor {
                    epoch: 1,
                    sequence: 2,
                },
                reason: GapReason::Lag,
            }),
            409,
        ),
        (None, 409),
    ] {
        let (t, backend) = setup();
        open(&t).await;
        get(&t, "permission/request").await;
        let target = t.lock().focused.clone().unwrap();
        let key = DecisionKey {
            target: target.clone(),
            request_id: "per_demo".into(),
        };
        let answer = GatewayApprovalAnswer::Approval { option_id: 4 };
        let path = "session/ses_demo/form/frm_demo/reply";
        let input = json!({"answer":{"2":"test"}});
        {
            let mut screen = t.lock();
            let generation = screen.generation;
            if let Some(obs) = observation {
                screen
                    .attachment
                    .as_mut()
                    .unwrap()
                    .projection
                    .apply_observation(generation, obs)
                    .unwrap();
            } else {
                screen.core.apply(DriveEvent::RefreshApprovals { target });
            }
        }
        if status != 204 {
            assert_eq!(send(&t, path, Some(input.clone())).await.status, status);
            assert_eq!(
                t.submit_answer(key.clone(), answer.clone(), None).await,
                None
            );
            assert!(backend.answers.lock().unwrap().is_empty());
            if status == 401 {
                continue;
            }
            get(&t, "session/ses_demo/message").await;
            get(&t, "permission/request").await;
        }
        assert_eq!(send(&t, path, Some(input)).await.status, 204);
        assert_eq!(
            t.submit_answer(key, answer, None).await,
            Some(ApprovalDecideReply::SavedDecision {})
        );
        assert_eq!(backend.answers.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn refocusing_does_not_resurrect_the_previous_attachments_offers() {
    let (t, backend) = setup();
    open(&t).await;
    get(&t, "permission/request").await;
    let key = DecisionKey {
        target: t.lock().focused.clone().unwrap(),
        request_id: "per_demo".into(),
    };
    t.detach();
    assert!(t.open_session("ses_demo").await);
    for attached in [false, true] {
        if attached {
            get(&t, "session/ses_demo/message").await;
        }
        assert_eq!(
            send(
                &t,
                "session/ses_demo/form/frm_demo/reply",
                Some(json!({"answer":{"2":"test"}}))
            )
            .await
            .status,
            409
        );
        assert_eq!(
            t.submit_answer(
                key.clone(),
                GatewayApprovalAnswer::Approval { option_id: 4 },
                None
            )
            .await,
            None
        );
        assert!(backend.answers.lock().unwrap().is_empty());
    }
    get(&t, "permission/request").await;
    assert_eq!(
        t.submit_answer(key, GatewayApprovalAnswer::Approval { option_id: 4 }, None)
            .await,
        Some(ApprovalDecideReply::SavedDecision {})
    );
}

#[tokio::test]
async fn encoded_question_limit_is_checked_before_an_operation_is_started() {
    let (transport, backend) = setup();
    open(&transport).await;
    get(&transport, "form").await;
    let overhead =
        json!({"kind":"answered","fields":[{"fieldId":2,"value":{"kind":"text","value":""}}]})
            .to_string()
            .len();
    let capacity = 128 * 1024 - overhead;
    let exact = format!("{}{}", "\"".repeat(capacity / 2), "a".repeat(capacity % 2));
    let path = "session/ses_demo/form/frm_demo/reply";
    let response = send(
        &transport,
        path,
        Some(json!({"answer":{"2":format!("{exact}a")}})),
    )
    .await;
    assert_eq!(response.status, 400);
    let body: serde_json::Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(
        body["message"],
        "This answer is too long. It can hold up to 128 KB."
    );
    assert!(backend.answers.lock().unwrap().is_empty());
    assert!(transport.with_driving_core(|core| core.pending_decisions().is_empty()));
    assert_eq!(
        send(&transport, path, Some(json!({"answer":{"2":exact}})))
            .await
            .status,
        204
    );
    assert_eq!(backend.answers.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancel_only_settles_a_visible_question_in_the_focused_chat() {
    use adapter_api::{
        client::Client,
        generated::{FormID, SessionFormCancelInput},
    };
    use std::sync::Arc;
    let (transport, backend) = setup();
    open(&transport).await;
    get(&transport, "form").await;
    let mut events = send(&transport, "event", None).await;
    super::event(&mut events, "server.connected").await;
    let client = Client::with_transport("http://switchboard.invalid", Arc::new(transport)).unwrap();
    let cancel = |session: &str, request: &str| SessionFormCancelInput {
        session_id: session.into(),
        form_id: FormID(request.into()),
        message: None,
    };

    for (session, request, message) in [
        ("ses_other", "frm_demo", "Return to the chat to respond."),
        ("ses_demo", "per_demo", "This question is no longer open."),
        ("ses_demo", "frm_absent", "This question is no longer open."),
    ] {
        let error = client
            .session_form_cancel(&cancel(session, request))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), message);
    }
    assert!(backend.answers.lock().unwrap().is_empty());

    client
        .session_form_cancel(&cancel("ses_demo", "frm_demo"))
        .await
        .unwrap();
    use futures_util::FutureExt;
    let settled = super::event(&mut events, "form.cancelled")
        .now_or_never()
        .unwrap();
    assert_eq!(
        settled["data"],
        json!({"sessionID":"ses_demo","id":"frm_demo"})
    );
    assert_eq!(backend.answers.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn unsaved_decisions_never_acknowledge_a_form() {
    use super::{Backend, Value, setup_with_backend};
    use ApprovalDecideReply as Reply;
    for (reply, message) in [
        (
            Reply::AlreadyDecided {
                reason: "answered elsewhere".into(),
            },
            "Already answered elsewhere.",
        ),
        (
            Reply::Unavailable {
                reason: "offline".into(),
            },
            "Could not save your response.",
        ),
        (
            Reply::Invalid {
                reason: "invalid answer".into(),
            },
            "Check your answer and try again.",
        ),
        (
            Reply::TooLate {
                reason: "private".into(),
            },
            "This question is no longer open.",
        ),
        (
            Reply::NotVisible {
                reason: "private".into(),
            },
            "You can no longer see this question.",
        ),
        (
            Reply::OperationConflict {
                reason: "private".into(),
            },
            "This response conflicts with an earlier one.",
        ),
    ] {
        let (transport, backend) = setup_with_backend(Backend {
            decision_reply: Some(reply.clone()),
            ..Default::default()
        });
        open(&transport).await;
        get(&transport, "permission/request").await;
        get(&transport, "form").await;
        let response = send(
            &transport,
            "session/ses_demo/form/frm_demo/reply",
            Some(json!({"answer":{"2":"test"}})),
        )
        .await;
        assert_eq!(response.status, 409, "{reply:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&response.bytes().await.unwrap()).unwrap(),
            json!({"message":message})
        );
        assert_eq!(backend.answers.lock().unwrap().len(), 1);
    }
}
