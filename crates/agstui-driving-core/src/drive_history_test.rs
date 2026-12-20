use crate::{
    ApprovalListState, ApprovalSlot, CommandKind, CommandLifecycle as Life,
    CommandReplyOrigin as Origin, DecisionKey, DriveEffect as Fx, DriveEvent as E,
    DriveRejection as Reject, DrivingCore, PendingDecision, TrackedCommand,
    fixtures::{
        ReplyRule, decision, interrupt, outcomes, prompt, result, status_refusal, target, waiting,
    },
    oracle::{COMMAND, METADATA, Model, Step},
};
use agentstudio_gateway_contract::{
    local_approval_wire::{
        ApprovalDecideArguments, ApprovalDecideReply, GatewayApprovalAnswer,
        SessionApprovalsArguments, SessionApprovalsReply,
    },
    session_command_wire::{
        SessionCommandArguments, SessionCommandOutcome as Outcome, SessionCommandStatusArguments,
    },
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use serde_json::json;
use std::collections::VecDeque;

const REQUIRED: &[&str] = &[
    "prompt",
    "interrupt",
    "duplicate",
    "turn guard",
    "failure",
    "poll",
    "double poll",
    "wire poll policy",
    "status refused",
    "late failure",
    "detach",
    "range",
    "duplicate range",
    "range failure",
    "range ready",
    "refresh",
    "stale list",
    "offered",
    "unavailable",
    "decision",
    "conflict",
    "decision lost",
    "decision unavailable",
    "retry",
    "stale attempt",
    "settled",
    "filtered",
    "create",
    "create lost",
    "create retry",
    "stale create",
    "created",
    "create refused",
    "capabilities",
    "stale capabilities",
    "capabilities ready",
    "list",
    "stale timeout",
    "partial",
    "timeout",
    "focus",
    "stale switch",
    "focused",
];

fn submit(id: &'static str, turn: Option<String>) -> Step {
    let (event, kind, label, request) = if let Some(t) = &turn {
        (
            interrupt(target(), id, t),
            CommandKind::Interrupt,
            "interrupt",
            json!({"requestId":id,"action":{"kind":"interruptTurn","targetTurnId":t}}),
        )
    } else {
        (
            prompt(id),
            CommandKind::Prompt,
            "prompt",
            json!({"requestId":id,"action":{"kind":"startTurn","text":"draft"}}),
        )
    };
    let arguments = SessionCommandArguments {
        target: target(),
        request: request.as_object().unwrap().clone(),
    };
    Step::new(event, label, move |m| {
        m.commands.insert(
            id.into(),
            TrackedCommand {
                target: target(),
                command_id: id.into(),
                kind,
                returned_text: turn.is_none().then(|| "draft".into()),
                turn_id: turn,
                lifecycle: Life::Submitting,
                router_reply: None,
                detached_reconciling: false,
            },
        );
    })
    .emits(if kind == CommandKind::Prompt {
        Fx::SubmitCommand {
            arguments,
            budget: COMMAND,
        }
    } else {
        Fx::InterruptCommand {
            arguments,
            budget: COMMAND,
        }
    })
}

fn poll() -> Step {
    Step::new(E::PollUnknownCommands { target: target() }, "poll", |m| {
        m.commands.get_mut("p").unwrap().lifecycle = Life::Wire(Outcome::CheckingStatus);
    })
    .emits(Fx::CheckCommandStatus {
        arguments: SessionCommandStatusArguments {
            target: target(),
            command_id: "p".into(),
        },
        budget: COMMAND,
    })
}

fn commands(index: usize, turn: String, rounds: u64) -> VecDeque<Step> {
    let mut steps = VecDeque::from([
        submit("p", None),
        submit("i", Some(turn.clone())),
        Step::new(interrupt(target(), "j", &turn), "turn guard", |_| {}).emits(Fx::Rejected(
            Reject::DuplicateInFlightInterrupt {
                target: target(),
                turn_id: turn,
            },
        )),
        Step::new(interrupt(target(), "i", "other"), "duplicate", |_| {}).emits(Fx::Rejected(
            Reject::DuplicateCommandId {
                command_id: "i".into(),
            },
        )),
        Step::new(
            E::CommandCallFailed {
                target: target(),
                command_id: "p".into(),
                origin: Origin::Submit,
                cause: "lost".into(),
            },
            "failure",
            |m| {
                m.commands.get_mut("p").unwrap().lifecycle = Life::UncertainTransport {
                    cause: "lost".into(),
                }
            },
        ),
    ]);
    for _ in 0..rounds {
        steps.push_back(poll());
        steps.push_back(Step::new(
            E::PollUnknownCommands { target: target() },
            "double poll",
            |_| {},
        ));
        steps.push_back(Step::new(
            E::CommandAnswered {
                target: target(),
                origin: Origin::StatusCheck,
                result: result("p", status_refusal()),
            },
            "status refused",
            |m| {
                m.commands.get_mut("p").unwrap().lifecycle = Life::UncertainTransport {
                    cause: "status check not taken: NoRoom".into(),
                }
            },
        ));
    }
    steps.push_back(Step::new(
        E::SessionDetached { target: target() },
        "detach",
        |m| {
            for entry in m.commands.values_mut() {
                entry.detached_reconciling = true;
            }
            if m.focus == Some(target()) {
                m.focus = None;
                m.ack = None;
            }
        },
    ));
    steps.push_back(poll());
    // Vary the wire outcome on a separate, fresh submission. Status NotTaken
    // has different semantics and was exercised above.
    steps.push_back(submit("wire", None));
    let (label, outcome, rule) = outcomes()[index].clone();
    let mut reply = result("wire", outcome.clone());
    reply.router_reply = Some(json!({"refusal":index}));
    steps.push_back(Step::new(
        E::CommandAnswered {
            target: target(),
            origin: Origin::Submit,
            result: reply,
        },
        label,
        move |m| {
            let command = m.commands.get_mut("wire").unwrap();
            command.lifecycle = Life::Wire(outcome);
            command.router_reply = Some(json!({"refusal":index}));
        },
    ));
    let mut check = Step::new(
        E::PollUnknownCommands { target: target() },
        "wire poll policy",
        move |m| {
            if rule == ReplyRule::Poll {
                m.commands.get_mut("wire").unwrap().lifecycle = Life::Wire(Outcome::CheckingStatus);
            }
        },
    );
    if rule == ReplyRule::Poll {
        check = check.emits(Fx::CheckCommandStatus {
            arguments: SessionCommandStatusArguments {
                target: target(),
                command_id: "wire".into(),
            },
            budget: COMMAND,
        });
    }
    steps.push_back(check);
    if rule == ReplyRule::Terminal {
        steps.push_back(Step::new(
            E::CommandCallFailed {
                target: target(),
                command_id: "wire".into(),
                origin: Origin::Submit,
                cause: "late".into(),
            },
            "late failure",
            |_| {},
        ));
    }
    steps.push_back(
        Step::new(prompt("wire"), "duplicate", |_| {}).emits(Fx::Rejected(
            Reject::DuplicateCommandId {
                command_id: "wire".into(),
            },
        )),
    );
    steps
}

fn approvals(option_id: u8, attempts: u64) -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    for generation in 1..=2 {
        steps.push_back(
            Step::new(
                E::RefreshApprovals { target: target() },
                "refresh",
                move |m| {
                    m.approvals = Some(ApprovalSlot {
                        latest_generation: generation,
                        state: ApprovalListState::Unknown,
                        terminally_decided: Default::default(),
                    });
                },
            )
            .emits(Fx::ListApprovals {
                generation,
                arguments: SessionApprovalsArguments { target: target() },
                budget: METADATA,
            }),
        );
    }
    let ready = |generation| E::ApprovalsAnswered {
        target: target(),
        generation,
        reply: SessionApprovalsReply::Ready {
            items: vec![waiting("r"), waiting("s")],
        },
    };
    steps.push_back(Step::new(
        E::ApprovalsCallFailed {
            target: target(),
            generation: 2,
            cause: "offline".into(),
        },
        "unavailable",
        |m| {
            m.approvals.as_mut().unwrap().state = ApprovalListState::Unavailable {
                generation: 2,
                reason: "offline".into(),
            }
        },
    ));
    steps.push_back(Step::new(ready(1), "stale list", |_| {}));
    steps.push_back(
        Step::new(E::RefreshApprovals { target: target() }, "refresh", |m| {
            m.approvals.as_mut().unwrap().latest_generation = 3
        })
        .emits(Fx::ListApprovals {
            generation: 3,
            arguments: SessionApprovalsArguments { target: target() },
            budget: METADATA,
        }),
    );
    steps.push_back(Step::new(ready(3), "offered", |m| {
        m.approvals.as_mut().unwrap().state = ApprovalListState::Ready {
            generation: 3,
            items: vec![waiting("r"), waiting("s")],
        };
    }));
    let saved = |attempt| E::DecisionAnswered {
        target: target(),
        request_id: "r".into(),
        operation_id: "op".into(),
        attempt,
        reply: ApprovalDecideReply::SavedDecision {},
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
            steps.push_back(
                Step::new(E::RefreshApprovals { target: target() }, "refresh", |m| {
                    m.approvals.as_mut().unwrap().latest_generation = 4;
                })
                .emits(Fx::ListApprovals {
                    generation: 4,
                    arguments: SessionApprovalsArguments { target: target() },
                    budget: METADATA,
                }),
            );
            steps.push_back(
                Step::new(decision(16), "conflict", |_| {}).emits(Fx::Rejected(
                    Reject::PendingDecisionConflict {
                        target: target(),
                        request_id: "r".into(),
                    },
                )),
            );
        } else {
            steps.push_back(Step::new(saved(attempt - 1), "stale attempt", |_| {}));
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
                        reply: ApprovalDecideReply::Unavailable {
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
    steps.push_back(Step::new(saved(attempts), "settled", |m| {
        m.decisions.clear();
        m.approvals.as_mut().unwrap().state = ApprovalListState::Ready {
            generation: 3,
            items: vec![waiting("s")],
        };
        m.approvals
            .as_mut()
            .unwrap()
            .terminally_decided
            .insert("r".into());
    }));
    steps.push_back(Step::new(ready(4), "filtered", |m| {
        m.approvals.as_mut().unwrap().state = ApprovalListState::Ready {
            generation: 4,
            items: vec![waiting("s")],
        }
    }));
    steps
}

#[test]
fn interleaved_calls_match_the_model_after_every_event() {
    use crate::session_history::{creates, focus, lists, metadata, ranges};
    let mut labels = outcomes().map(|(label, _, _)| label).to_vec();
    labels.extend_from_slice(REQUIRED);
    let mut reach = ReachTracker::new(&labels);
    hegel::Hegel::new(|case| {
        let wire = case.draw(gs::integers::<usize>().max_value(13));
        let turn = case.draw(gs::integers::<u64>()).to_string();
        let retries = case.draw(gs::integers::<u64>().min_value(1).max_value(4));
        let choice = case.draw(gs::integers::<u8>().min_value(1).max_value(15));
        let attempts = case.draw(gs::integers::<u64>().min_value(2).max_value(5));
        let flags = case.draw(gs::integers::<u8>().max_value(15));
        let mut queues = vec![
            commands(wire, turn, retries),
            approvals(choice, attempts),
            focus(),
            lists(flags & 1 != 0, flags & 2 != 0),
            creates(flags & 4 != 0),
            ranges(flags & 8 != 0),
            metadata(),
        ];
        let mut model = Model::default();
        let mut core = DrivingCore::new();
        while !queues.is_empty() {
            let selected = case.draw(gs::integers::<usize>().max_value(queues.len() - 1));
            let step = queues[selected].pop_front().unwrap();
            let label = step.run(&mut model, &mut core);
            reach.mark(label);
            if queues[selected].is_empty() {
                queues.swap_remove(selected);
            }
        }
    })
    .settings(campaign_settings("agstui_driving_core", 256))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
}
