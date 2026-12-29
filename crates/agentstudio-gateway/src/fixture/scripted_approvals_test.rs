use super::*;
#[tokio::test]
async fn an_outside_turn_and_a_wait_decided_elsewhere_publish_both_edges() {
    use crate::approvals::session_approval_source::{ApprovalDecision, SessionApprovalSource};
    use agentstudio_gateway_contract::{
        local_approval_wire::{ApprovalDecideReply, GatewayApprovalAnswer},
        observation_records::TurnActivity,
    };
    use serde_json::json;
    let id = "01938a3e-7c2d-7a11-8b22-3344556678b1";
    let script = json!({"turns":[],"liveScript":[
        [{"kind":"turnChanged","turnId":"outside","state":"running"}],
        [{"kind":"raiseApproval","request":{
            "kind":"providerApproval","requestId":id,"sessionId":"01938a3e-7c2d-7a11-8b22-3344556677c2",
            "offer":{"title":"Read","description":null,"subject":"docs/guide.md","options":[
                {"id":1,"label":"Allow once","effect":"allow","lasts":{"kind":"thisRequest"}},
                {"id":2,"label":"Reject","effect":"decline","lasts":{"kind":"thisRequest"}}]},
            "state":{"kind":"waiting","status":"pending"},
            "window":{"raisedAt":"2026-12-11T10:00:00Z","deadline":"2026-12-11T11:00:00Z"}
        }}],
        [{"kind":"turnChanged","turnId":"outside","state":"ended"}]
    ]});
    let clock = Arc::new(TrackedClock::default());
    let source = Arc::new(
        FixtureSessionSource::from_recorded_turns_json(&script.to_string(), clock.clone()).unwrap(),
    );
    source.enable_daily_driving();
    let signals = source.clone();
    let approvals = source
        .scripted_approvals()
        .with_changes(Arc::new(move |target| {
            signals.approvals_changed(target).unwrap()
        }));
    let target = fixture_target();
    assert!(
        approvals
            .list_waiting_approvals(&target)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(source.publish_next_scripted_batch().unwrap());
    assert!(source.publish_next_scripted_batch().unwrap());
    assert!(
        approvals
            .list_waiting_approvals(&target)
            .await
            .unwrap()
            .is_empty()
    );
    clock.advance(Duration::from_millis(499));
    assert!(
        approvals
            .list_waiting_approvals(&target)
            .await
            .unwrap()
            .is_empty()
    );
    clock.advance(Duration::from_millis(1));
    assert_eq!(
        approvals.list_waiting_approvals(&target).await.unwrap()[0].request_id(),
        id
    );
    for _ in 0..2 {
        let decision = ApprovalDecision {
            request_id: id.into(),
            operation_id: "01938a3e-7c2d-7d11-8b22-3344556679a1".into(),
            answer: GatewayApprovalAnswer::Approval { option_id: 1 },
        };
        assert_eq!(
            approvals.decide_approval(&target, decision).await.unwrap(),
            ApprovalDecideReply::SavedDecision {}
        );
    }
    assert!(
        approvals
            .list_waiting_approvals(&target)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(source.publish_next_scripted_batch().unwrap());
    let events = source
        .snapshot()
        .unwrap()
        .1
        .into_iter()
        .map(|r| r.event)
        .collect::<Vec<_>>();
    assert_eq!(
        events,
        [
            TranscriptEvent::TurnActivity {
                turn_id: "outside".into(),
                activity: TurnActivity::Running
            },
            TranscriptEvent::ApprovalsChanged,
            TranscriptEvent::ApprovalsChanged,
            TranscriptEvent::TurnActivity {
                turn_id: "outside".into(),
                activity: TurnActivity::Ended
            },
        ]
    );
}

#[tokio::test]
async fn only_the_created_session_receives_the_delayed_request_after_one_failed_read() {
    use crate::approvals::session_approval_source::SessionApprovalSource;
    use serde_json::json;
    let id = "01938a3e-7c2d-7a11-8b22-3344556678b1";
    let script = json!({"turns":[],"liveScript":[[{"kind":"raiseApproval","createdSession":true,"failFirst":true,"request":{
        "kind":"providerApproval","requestId":id,"sessionId":"01938a3e-7c2d-7a11-8b22-3344556677c2",
        "offer":{"title":"Read","description":null,"subject":"docs/guide.md","options":[
            {"id":1,"label":"Allow once","effect":"allow","lasts":{"kind":"thisRequest"}},
            {"id":2,"label":"Reject","effect":"decline","lasts":{"kind":"thisRequest"}}]},
        "state":{"kind":"waiting","status":"pending"},
        "window":{"raisedAt":"2026-12-11T10:00:00Z","deadline":"2026-12-11T11:00:00Z"}
    }}]]});
    let clock = Arc::new(TrackedClock::default());
    let source =
        FixtureSessionSource::from_recorded_turns_json(&script.to_string(), clock.clone()).unwrap();
    let approvals = source.scripted_approvals();
    let child = fixture_session("ses_daily_created");
    source
        .register_child(&child.session_id, clock.clone(), None)
        .unwrap();
    assert!(source.publish_next_scripted_batch().unwrap());
    let events = source.session_named(&child).unwrap().snapshot().unwrap().1;
    assert!(matches!(
        events.as_slice(),
        [OrderedRecord {
            event: TranscriptEvent::ApprovalsChanged,
            ..
        }]
    ));
    assert!(approvals.list_waiting_approvals(&child).await.is_err());
    assert!(
        approvals
            .list_waiting_approvals(&child)
            .await
            .unwrap()
            .is_empty()
    );
    clock.advance(Duration::from_secs(1));
    assert_eq!(
        approvals.list_waiting_approvals(&child).await.unwrap()[0].request_id(),
        id
    );
    assert!(
        approvals
            .list_waiting_approvals(&fixture_target())
            .await
            .unwrap()
            .is_empty()
    );
}
