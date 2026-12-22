use super::{get, open, send, setup};
use agentstudio_gateway_contract::{
    local_approval_wire::{ApprovalDecideReply, GatewayApprovalAnswer},
    observation_records::{Cursor, EndReason, GapReason, SessionObservation},
};
use agstui_driving_core::{DecisionKey, DriveEvent};
use serde_json::json;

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
                "session/ses_demo/permission/per_demo/reply",
                Some(json!({"decision":"once"}))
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
