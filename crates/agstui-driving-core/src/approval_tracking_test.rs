use crate::{
    APPROVAL_CALL_BUDGET, ApprovalListState as List, DecisionKey, DriveEffect as Effect,
    DriveEvent as Event, DriveRejection as Reject, DrivingCore,
    fixtures::{decision, other, question, question_answer, target, waiting},
};
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply as Reply, SessionApprovalsReply,
};

fn answer(attempt: u64, reply: Reply) -> Event {
    Event::DecisionAnswered {
        target: target(),
        request_id: "r".into(),
        operation_id: "op".into(),
        attempt,
        reply,
    }
}
fn ready(generation: u64) -> Event {
    Event::ApprovalsAnswered {
        target: target(),
        generation,
        reply: SessionApprovalsReply::Ready {
            items: vec![waiting("r"), waiting("s")],
        },
    }
}
#[test]
fn list_failures_stay_visible_and_generations_are_per_session() {
    let mut core = DrivingCore::new();
    for session in [target(), other(), target()] {
        core.apply(Event::RefreshApprovals { target: session });
    }
    assert_eq!(core.approvals(&other()).unwrap().latest_generation, 1);
    core.apply(Event::ApprovalsCallFailed {
        target: target(),
        generation: 2,
        cause: "offline".into(),
    });
    core.apply(ready(1));
    assert_eq!(
        core.approvals(&target()).unwrap().state,
        List::Unavailable {
            approvals_unreadable_since_ms: None,
            generation: 2,
            reason: "offline".into()
        }
    );
    core.apply(Event::RefreshApprovals { target: target() });
    core.apply(Event::ApprovalsAnswered {
        target: target(),
        generation: 3,
        reply: SessionApprovalsReply::Unavailable {
            reason: "hidden".into(),
        },
    });
    core.apply(Event::ApprovalsCallFailed {
        target: target(),
        generation: 2,
        cause: "old".into(),
    });
    assert_eq!(
        core.approvals(&target()).unwrap().state,
        List::Unavailable {
            approvals_unreadable_since_ms: None,
            generation: 3,
            reason: "hidden".into()
        }
    );
}

#[test]
fn retry_keeps_identity_and_only_current_attempt_can_settle() {
    let mut core = DrivingCore::new();
    let key = DecisionKey {
        target: target(),
        request_id: "r".into(),
    };
    let initial = core.apply(decision(1));
    let [
        Effect::DecideApproval {
            arguments,
            attempt: 1,
            budget: APPROVAL_CALL_BUDGET,
        },
    ] = initial.as_slice()
    else {
        panic!("missing first decision")
    };
    let retry = Event::RetryPendingDecision {
        target: target(),
        request_id: "r".into(),
    };
    for event in [decision(1), retry.clone()] {
        assert!(matches!(
            core.apply(event).as_slice(),
            [Effect::Rejected(Reject::DecisionAlreadyInFlight { .. })]
        ));
    }
    let mut conflict = decision(1);
    if let Event::SubmitDecision { operation_id, .. } = &mut conflict {
        *operation_id = "changed".into();
    }
    for event in [decision(2), conflict] {
        assert!(matches!(
            core.apply(event).as_slice(),
            [Effect::Rejected(Reject::PendingDecisionConflict { .. })]
        ));
    }
    let failed = Event::DecisionCallFailed {
        target: target(),
        request_id: "r".into(),
        operation_id: "op".into(),
        attempt: 1,
        cause: "lost".into(),
    };
    for (attempt, event) in [
        (2, failed.clone()),
        (
            3,
            answer(
                2,
                Reply::Unavailable {
                    reason: "busy".into(),
                },
            ),
        ),
    ] {
        core.apply(event);
        assert!(!core.pending_decisions()[&key].in_flight);
        assert_eq!(
            core.apply(retry.clone()),
            vec![Effect::DecideApproval {
                arguments: arguments.clone(),
                attempt,
                budget: APPROVAL_CALL_BUDGET
            }]
        );
    }
    let current = core.pending_decisions()[&key].clone();
    for event in [
        failed,
        answer(2, Reply::SavedDecision {}),
        Event::DecisionCallFailed {
            target: target(),
            request_id: "r".into(),
            operation_id: "other".into(),
            attempt: 3,
            cause: "lost".into(),
        },
        Event::DecisionAnswered {
            target: other(),
            request_id: "r".into(),
            operation_id: "op".into(),
            attempt: 3,
            reply: Reply::SavedDecision {},
        },
    ] {
        core.apply(event);
        assert_eq!(core.pending_decisions()[&key], current);
    }
    core.apply(answer(3, Reply::SavedDecision {}));
    assert!(core.pending_decisions().is_empty());
    assert!(matches!(
        core.apply(retry).as_slice(),
        [Effect::Rejected(Reject::NoPendingDecision { .. })]
    ));
}

#[test]
fn settled_requests_stay_hidden_and_reject_resubmission() {
    for reply in [
        Reply::SavedDecision {},
        Reply::AlreadyDecided { reason: "a".into() },
        Reply::TooLate { reason: "b".into() },
    ] {
        let mut core = DrivingCore::new();
        core.apply(Event::RefreshApprovals { target: target() });
        core.apply(ready(1));
        core.apply(decision(1));
        core.apply(Event::RefreshApprovals { target: target() });
        core.apply(answer(1, reply));
        assert!(core.pending_decisions().is_empty());
        for generation in [1, 2] {
            if generation == 2 {
                core.apply(ready(2));
            }
            let slot = core.approvals(&target()).unwrap();
            assert!(slot.terminally_decided.contains("r"));
            assert_eq!(
                slot.state,
                List::Ready {
                    generation,
                    items: vec![waiting("s")].into()
                }
            );
        }
        assert_eq!(
            core.apply(decision(2)),
            vec![Effect::Rejected(Reject::PendingDecisionConflict {
                target: target(),
                request_id: "r".into()
            })]
        );
    }
}

#[test]
fn failed_operations_leave_questions_visible_for_a_fresh_answer() {
    for reply in [
        Reply::Invalid {
            reason: "required".into(),
        },
        Reply::OperationConflict {
            reason: "reused".into(),
        },
        Reply::NotVisible {
            reason: "visibility".into(),
        },
    ] {
        let mut core = DrivingCore::new();
        let items = vec![question("r"), waiting("s")];
        let refresh = |core: &mut DrivingCore, generation| {
            core.apply(Event::RefreshApprovals { target: target() });
            core.apply(Event::ApprovalsAnswered {
                target: target(),
                generation,
                reply: SessionApprovalsReply::Ready {
                    items: items.clone(),
                },
            });
        };
        refresh(&mut core, 1);
        let submit = |operation_id: &str, text: &str| Event::SubmitDecision {
            target: target(),
            request_id: "r".into(),
            operation_id: operation_id.into(),
            answer: question_answer(text),
        };
        assert!(matches!(
            core.apply(submit("op", "")).as_slice(),
            [Effect::DecideApproval { attempt: 1, .. }]
        ));
        core.apply(answer(1, reply));
        assert!(core.pending_decisions().is_empty());
        for generation in [1, 2] {
            if generation == 2 {
                refresh(&mut core, 2);
            }
            let slot = core.approvals(&target()).unwrap();
            assert!(slot.terminally_decided.is_empty());
            assert_eq!(
                slot.state,
                List::Ready {
                    generation,
                    items: items.clone().into()
                }
            );
        }
        assert_eq!(
            core.apply(submit("fresh", "main")),
            vec![Effect::DecideApproval {
                arguments: ApprovalDecideArguments {
                    target: target(),
                    request_id: "r".into(),
                    operation_id: "fresh".into(),
                    answer: question_answer("main")
                },
                attempt: 1,
                budget: APPROVAL_CALL_BUDGET
            }]
        );
        let fresh = core.pending_decisions().clone();
        core.apply(answer(1, Reply::SavedDecision {}));
        assert_eq!(core.pending_decisions(), &fresh);
    }
}

#[test]
fn decision_keys_isolate_services_endpoints_sessions_and_requests() {
    let mut core = DrivingCore::new();
    let mut service = target();
    service.endpoint.service_id = "00000000-0000-7000-8000-000000000002".into();
    let mut session = target();
    session.session_id = "sibling".into();
    let targets = [target(), service, other(), session];
    for (i, owner) in targets.iter().enumerate() {
        for request in ["r", "s"] {
            let effect=core.apply(Event::SubmitDecision{target:owner.clone(),request_id:request.into(),operation_id:format!("op-{i}-{request}"),answer:agentstudio_gateway_contract::local_approval_wire::GatewayApprovalAnswer::Approval{option_id:1}});
            assert!(matches!(
                effect.as_slice(),
                [Effect::DecideApproval { attempt: 1, .. }]
            ));
        }
        core.apply(Event::RefreshApprovals {
            target: owner.clone(),
        });
    }
    assert_eq!(core.pending_decisions().len(), 8);
    core.apply(Event::DecisionAnswered {
        target: target(),
        request_id: "r".into(),
        operation_id: "op-0-r".into(),
        attempt: 1,
        reply: Reply::SavedDecision {},
    });
    assert_eq!(core.pending_decisions().len(), 7);
    for owner in targets {
        let slot = core.approvals(&owner).unwrap();
        assert_eq!(slot.latest_generation, 1);
        assert_eq!(slot.terminally_decided.contains("r"), owner == target());
        assert!(core.pending_decisions().contains_key(&DecisionKey {
            target: owner,
            request_id: "s".into()
        }));
    }
}

#[test]
fn detach_invalidates_the_pending_refresh_but_preserves_terminal_decisions() {
    let mut core = DrivingCore::new();
    let refresh = || Event::RefreshApprovals { target: target() };
    core.apply(refresh());
    core.apply(ready(1));
    assert_eq!(
        core.approvals(&target()).unwrap().fresh_items().unwrap(),
        &[waiting("r"), waiting("s")]
    );
    core.apply(decision(1));
    core.apply(refresh());
    let slot = core.approvals(&target()).unwrap();
    assert!(slot.is_refreshing() && slot.fresh_items().is_none());
    core.apply(Event::SessionDetached { target: target() });
    core.apply(answer(1, Reply::SavedDecision {}));
    core.apply(ready(2));
    let slot = core.approvals(&target()).unwrap();
    assert_eq!(slot.latest_generation, 3);
    assert_eq!(slot.state, List::Unknown);
    assert!(slot.terminally_decided.contains("r"));
    core.apply(refresh());
    core.apply(ready(2));
    assert!(core.approvals(&target()).unwrap().fresh_items().is_none());
    core.apply(ready(4));
    assert_eq!(
        core.approvals(&target()).unwrap().fresh_items().unwrap(),
        &[waiting("s")]
    );
}
