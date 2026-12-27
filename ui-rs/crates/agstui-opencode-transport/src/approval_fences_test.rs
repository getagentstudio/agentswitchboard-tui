use super::{get, open, send, setup};
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, GatewayApprovalAnswer},
    observation_records::{Cursor, EndReason, GapReason, SessionObservation},
};
use agstui_driving_core::{DecisionKey, DriveEvent};
use serde_json::json;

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
    assert_eq!(body, json!({"error":"ambiguous approval request"}));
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
        (Some(ended(EndReason::NotAdmitted)), 403),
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
            if status == 403 {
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
