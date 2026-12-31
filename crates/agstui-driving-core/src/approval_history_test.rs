//! Approval refresh, retry and correction histories for the driving model.
use crate::{
    ApprovalListState, ApprovalSlot, DecisionKey, DriveEffect as Fx, DriveEvent as E,
    DriveRejection as Reject, PendingDecision,
    fixtures::{decision, other, question, question_answer, target, waiting},
    oracle::{METADATA, Step},
};
use agentstudio_gateway_contract::local_approval_wire::{
    ApprovalDecideArguments, ApprovalDecideReply as Reply, GatewayApprovalAnswer,
    SessionApprovalsArguments, SessionApprovalsReply,
};
use std::collections::VecDeque;

fn question_submit(operation_id: &'static str, text: &'static str, label: &'static str) -> Step {
    let answer = question_answer(text);
    let event = E::SubmitDecision {
        target: target(),
        request_id: "q".into(),
        operation_id: operation_id.into(),
        answer: answer.clone(),
    };
    let arguments = ApprovalDecideArguments {
        target: target(),
        request_id: "q".into(),
        operation_id: operation_id.into(),
        answer: answer.clone(),
    };
    Step::new(event, label, move |m| {
        let key = DecisionKey {
            target: target(),
            request_id: "q".into(),
        };
        m.decisions.insert(
            key.clone(),
            PendingDecision {
                key,
                operation_id: operation_id.into(),
                answer,
                attempt: 1,
                in_flight: true,
                last_error: None,
            },
        );
    })
    .emits(Fx::DecideApproval {
        arguments,
        attempt: 1,
        budget: METADATA,
    })
}

fn question_reply(reply: Reply) -> E {
    E::DecisionAnswered {
        target: target(),
        request_id: "q".into(),
        operation_id: "original".into(),
        attempt: 1,
        reply,
    }
}

// Record the generation at dispatch. Replies keep that anchor even when
// another queue detaches the target before the completion is delivered.
fn refresh() -> Step {
    Step::dynamic("refresh", |m| {
        let generation = m
            .approvals
            .as_ref()
            .map_or(0, |slot| slot.latest_generation)
            + 1;
        m.refresh_generations.push(generation);
        m.approvals
            .get_or_insert_with(|| ApprovalSlot {
                latest_generation: 0,
                state: ApprovalListState::Unknown,
                terminally_decided: Default::default(),
            })
            .latest_generation = generation;
        (
            E::RefreshApprovals { target: target() },
            Some(Fx::ListApprovals {
                generation,
                arguments: SessionApprovalsArguments { target: target() },
                budget: METADATA,
            }),
        )
    })
}

pub fn approvals(
    option_id: u8,
    attempts: u64,
    direct_unavailable: bool,
    settlement: u8,
    refusal: u8,
    refresh_first: bool,
) -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    steps.extend([refresh(), refresh()]);
    let ready = |generation| E::ApprovalsAnswered {
        target: target(),
        generation,
        reply: SessionApprovalsReply::Ready {
            items: vec![waiting("r"), waiting("s"), question("q")],
        },
    };
    let label = if direct_unavailable {
        "wire unavailable"
    } else {
        "unavailable"
    };
    steps.push_back(Step::dynamic(label, move |m| {
        let generation = m.refresh_generations[1];
        let slot = m.approvals.as_mut().unwrap();
        if slot.latest_generation == generation {
            slot.state = ApprovalListState::Unavailable {
                approvals_unreadable_since_ms: None,
                generation,
                reason: "offline".into(),
            };
        }
        let event = if direct_unavailable {
            E::ApprovalsAnswered {
                target: target(),
                generation,
                reply: SessionApprovalsReply::Unavailable {
                    reason: "offline".into(),
                },
            }
        } else {
            E::ApprovalsCallFailed {
                target: target(),
                generation,
                cause: "offline".into(),
            }
        };
        (event, None)
    }));
    steps.push_back(Step::dynamic("stale list", move |m| {
        (ready(m.refresh_generations[0]), None)
    }));
    steps.push_back(refresh());
    steps.push_back(Step::dynamic("offered", move |m| {
        let generation = m.refresh_generations[2];
        let slot = m.approvals.as_mut().unwrap();
        if slot.latest_generation == generation {
            slot.state = ApprovalListState::Ready {
                generation,
                items: vec![waiting("r"), waiting("s"), question("q")].into(),
            };
        }
        (ready(generation), None)
    }));
    let completion = |attempt, reply| E::DecisionAnswered {
        target: target(),
        request_id: "r".into(),
        operation_id: "op".into(),
        attempt,
        reply,
    };
    for attempt in 1..=attempts {
        let (event, label) = if attempt == 1 {
            (decision(option_id), "decision")
        } else {
            (
                E::RetryPendingDecision {
                    target: target(),
                    request_id: "r".into(),
                },
                "retry",
            )
        };
        let answer = GatewayApprovalAnswer::Approval { option_id };
        let arguments = ApprovalDecideArguments {
            target: target(),
            request_id: "r".into(),
            operation_id: "op".into(),
            answer: answer.clone(),
        };
        steps.push_back(
            Step::new(event, label, move |m| {
                let key = DecisionKey {
                    target: target(),
                    request_id: "r".into(),
                };
                m.decisions.insert(
                    key.clone(),
                    PendingDecision {
                        key,
                        operation_id: "op".into(),
                        answer,
                        attempt,
                        in_flight: true,
                        last_error: None,
                    },
                );
            })
            .emits(Fx::DecideApproval {
                attempt,
                arguments,
                budget: METADATA,
            }),
        );
        if attempt == 1 {
            steps.push_back(refresh());
            steps.push_back(
                Step::new(decision(16), "conflict", |_| {}).emits(Fx::Rejected(
                    Reject::PendingDecisionConflict {
                        target: target(),
                        request_id: "r".into(),
                    },
                )),
            );
        } else {
            steps.push_back(Step::new(
                completion(attempt - 1, Reply::SavedDecision {}),
                "stale attempt",
                |_| {},
            ));
        }
        if attempt < attempts {
            let (event, label) = if attempt % 2 == 1 {
                (
                    E::DecisionCallFailed {
                        target: target(),
                        request_id: "r".into(),
                        operation_id: "op".into(),
                        attempt,
                        cause: "lost".into(),
                    },
                    "decision lost",
                )
            } else {
                (
                    E::DecisionAnswered {
                        target: target(),
                        request_id: "r".into(),
                        operation_id: "op".into(),
                        attempt,
                        reply: Reply::Unavailable {
                            reason: "lost".into(),
                        },
                    },
                    "decision unavailable",
                )
            };
            steps.push_back(Step::new(event, label, |m| {
                let p = m.decisions.values_mut().next().unwrap();
                p.in_flight = false;
                p.last_error = Some("lost".into());
            }));
        }
    }
    steps.push_back(Step::ignored(
        E::DecisionAnswered {
            target: other(),
            request_id: "r".into(),
            operation_id: "op".into(),
            attempt: attempts,
            reply: Reply::SavedDecision {},
        },
        "foreign decision",
    ));
    let (reply, label) = match settlement {
        0 => (Reply::SavedDecision {}, "settled"),
        1 => (
            Reply::AlreadyDecided {
                reason: "another answer".into(),
            },
            "already decided",
        ),
        _ => (
            Reply::TooLate {
                reason: "closed".into(),
            },
            "too late",
        ),
    };
    steps.push_back(Step::new(completion(attempts, reply), label, |m| {
        m.decisions.clear();
        let generation = m.refresh_generations[2];
        let slot = m.approvals.as_mut().unwrap();
        // The fourth refresh is outstanding. Any additional bump is detach.
        if slot.latest_generation == generation + 1 {
            slot.state = ApprovalListState::Ready {
                generation,
                items: vec![waiting("s"), question("q")].into(),
            };
        } else {
            assert_eq!(slot.state, ApprovalListState::Unknown);
        }
        m.approvals
            .as_mut()
            .unwrap()
            .terminally_decided
            .insert("r".into());
    }));
    steps.push_back(
        Step::new(decision(option_id), "settled resubmit", |_| {}).emits(Fx::Rejected(
            Reject::PendingDecisionConflict {
                target: target(),
                request_id: "r".into(),
            },
        )),
    );
    steps.push_back(question_submit("original", "", "question"));
    let (reply, label) = match refusal {
        0 => (
            Reply::Invalid {
                reason: "missing text".into(),
            },
            "invalid",
        ),
        1 => (
            Reply::OperationConflict {
                reason: "reused".into(),
            },
            "operation conflict",
        ),
        _ => (
            Reply::NotVisible {
                reason: "hidden".into(),
            },
            "not visible",
        ),
    };
    steps.push_back(Step::new(question_reply(reply), label, |m| {
        m.decisions.remove(&DecisionKey {
            target: target(),
            request_id: "q".into(),
        });
    }));
    let refresh_label = if refresh_first {
        "filtered"
    } else {
        "filtered after correction"
    };
    let refreshed = Step::dynamic(refresh_label, move |m| {
        let generation = m.refresh_generations[3];
        let slot = m.approvals.as_mut().unwrap();
        if slot.latest_generation == generation {
            slot.state = ApprovalListState::Ready {
                generation,
                items: vec![waiting("s"), question("q")].into(),
            };
        } else {
            assert_eq!(slot.state, ApprovalListState::Unknown);
        }
        (ready(generation), None)
    });
    let corrected = question_submit("corrected", "main", "corrected question");
    if refresh_first {
        steps.extend([refreshed, corrected]);
    } else {
        steps.extend([corrected, refreshed]);
    }
    steps.push_back(Step::ignored(
        question_reply(Reply::SavedDecision {}),
        "old operation",
    ));
    steps
}
