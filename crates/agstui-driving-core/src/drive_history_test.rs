use crate::{
    CommandKind, CommandLifecycle as Life, CommandReplyOrigin as Origin, DriveEffect as Fx,
    DriveEvent as E, DriveRejection as Reject, DrivingCore, TrackedCommand,
    approval_history::approvals,
    fixtures::{ReplyRule, interrupt, other, outcomes, prompt, result, status_refusal, target},
    oracle::{COMMAND, Model, Step},
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionCommandArguments, SessionCommandOutcome as Outcome, SessionCommandStatusArguments,
    UnknownCommandCause,
};
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::generators as gs;
use serde_json::{Value, json};
use std::collections::VecDeque;

const REQUIRED: &[&str] = &[
    "prompt",
    "interrupt",
    "duplicate",
    "turn guard",
    "failure",
    "poll",
    "double poll",
    "double poll after reply first",
    "wire poll policy",
    "status refused",
    "status pollable",
    "status answered",
    "late failure",
    "detach",
    "detach evicts approvals",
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
    "wire unavailable",
    "foreign decision",
    "already decided",
    "too late",
    "settled resubmit",
    "question",
    "invalid",
    "operation conflict",
    "not visible",
    "corrected question",
    "old operation",
    "foreign command",
    "foreign range",
    "foreign capabilities",
    "premature status failure",
    "premature status reply",
    "late submit failure",
    "late unknown",
    "late in flight",
    "late cannot tell",
    "late not taken",
    "status failed",
    "submit settled during check",
    "detach after settlement",
    "filtered",
    "filtered after correction",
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

fn expected_poll(id: &'static str, rule: ReplyRule, label: &'static str) -> Step {
    let event = E::PollUnknownCommands { target: target() };
    if rule != ReplyRule::Poll {
        return Step::ignored(event, label);
    }
    Step::new(event, label, move |m| {
        m.commands.get_mut(id).unwrap().lifecycle = Life::Wire(Outcome::CheckingStatus);
    })
    .emits(Fx::CheckCommandStatus {
        arguments: SessionCommandStatusArguments {
            target: target(),
            command_id: id.into(),
        },
        budget: COMMAND,
    })
}

fn status_answer(id: &'static str, outcome: Outcome, payload: Value, label: &'static str) -> Step {
    let mut reply = result(id, outcome.clone());
    reply.router_reply = Some(payload.clone());
    Step::new(
        E::CommandAnswered {
            target: target(),
            origin: Origin::StatusCheck,
            result: reply,
        },
        label,
        move |m| {
            let command = m.commands.get_mut(id).unwrap();
            command.lifecycle = Life::Wire(outcome);
            command.router_reply = Some(payload);
        },
    )
}

struct PollRace {
    late: u8,
    failure_first: bool,
    status_kind: u8,
    pollable_index: usize,
}

fn failure(origin: Origin) -> E {
    E::CommandCallFailed {
        target: target(),
        command_id: "p".into(),
        origin,
        cause: "lost".into(),
    }
}

fn race_poll(steps: &mut VecDeque<Step>, race: PollRace) {
    steps.push_back(expected_poll("p", ReplyRule::Poll, "poll"));
    let (outcome, label) = match race.late {
        0 => (
            Outcome::Unknown {
                cause: UnknownCommandCause::LinkDropped,
            },
            "late unknown",
        ),
        1 => (Outcome::InFlight, "late in flight"),
        2 => (Outcome::CannotTellYet, "late cannot tell"),
        _ => (status_refusal(), "late not taken"),
    };
    let mut stale = result("p", outcome);
    stale.returned_text = Some("wrong draft".into());
    let reply = Step::ignored(
        E::CommandAnswered {
            target: target(),
            origin: Origin::Submit,
            result: stale,
        },
        label,
    );
    let failed = Step::ignored(failure(Origin::Submit), "late submit failure");
    if race.failure_first {
        steps.extend([failed, reply]);
    } else {
        steps.extend([reply, failed]);
    }
    steps.push_back(Step::ignored(
        E::PollUnknownCommands { target: target() },
        if race.failure_first {
            "double poll"
        } else {
            "double poll after reply first"
        },
    ));
    let (event, label, cause) = match race.status_kind {
        0 => (failure(Origin::StatusCheck), "status failed", "lost"),
        1 => (
            E::CommandAnswered {
                target: target(),
                origin: Origin::StatusCheck,
                result: result("p", status_refusal()),
            },
            "status refused",
            "status check not taken: NoRoom",
        ),
        _ => {
            let (_, outcome, _) = outcomes()
                .into_iter()
                .filter(|(_, _, rule)| *rule == ReplyRule::Poll)
                .nth(race.pollable_index)
                .unwrap();
            steps.push_back(status_answer(
                "p",
                outcome,
                json!({"status": "pollable"}),
                "status pollable",
            ));
            return;
        }
    };
    steps.push_back(Step::new(event, label, move |m| {
        m.commands.get_mut("p").unwrap().lifecycle = Life::UncertainTransport {
            cause: cause.into(),
        };
    }));
}

fn commands(
    index: usize,
    status_index: usize,
    turn: String,
    races: Vec<PollRace>,
    detach_first: bool,
) -> VecDeque<Step> {
    let mut steps = VecDeque::from([
        submit("p", None),
        Step::ignored(failure(Origin::StatusCheck), "premature status failure"),
        Step::ignored(
            E::CommandAnswered {
                target: target(),
                origin: Origin::StatusCheck,
                result: result("p", Outcome::Cancelled),
            },
            "premature status reply",
        ),
        Step::ignored(
            E::CommandAnswered {
                target: other(),
                origin: Origin::Submit,
                result: result("p", Outcome::Cancelled),
            },
            "foreign command",
        ),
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
        Step::new(failure(Origin::Submit), "failure", |m| {
            m.commands.get_mut("p").unwrap().lifecycle = Life::UncertainTransport {
                cause: "lost".into(),
            }
        }),
    ]);
    for race in races {
        race_poll(&mut steps, race);
    }
    steps.push_back(expected_poll("p", ReplyRule::Poll, "poll"));
    let settlement = Step::new(
        E::CommandAnswered {
            target: target(),
            origin: Origin::Submit,
            result: result("p", Outcome::OnRecord { receipt: 7 }),
        },
        "submit settled during check",
        |m| {
            let command = m.commands.get_mut("p").unwrap();
            command.lifecycle = Life::Wire(Outcome::OnRecord { receipt: 7 });
            command.router_reply = None;
        },
    );
    let label = if detach_first {
        "detach"
    } else {
        "detach after settlement"
    };
    let detach = Step::new(E::SessionDetached { target: target() }, label, move |m| {
        if let Some(slot) = &mut m.approvals {
            slot.latest_generation += 1;
            slot.state = crate::ApprovalListState::Unknown;
            m.extra_label = Some("detach evicts approvals");
        }
        m.commands.get_mut("i").unwrap().detached_reconciling = true;
        if detach_first {
            m.commands.get_mut("p").unwrap().detached_reconciling = true;
        }
        if m.focus == Some(target()) {
            m.focus = None;
            m.ack = None;
        }
    });
    if detach_first {
        steps.extend([detach, settlement]);
    } else {
        steps.extend([settlement, detach]);
    }
    steps.push_back(Step::ignored(failure(Origin::StatusCheck), "late failure"));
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
    steps.push_back(expected_poll("wire", rule, "wire poll policy"));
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
    // A separate failed submission lets every status result start from a live poll.
    steps.push_back(submit("status", None));
    steps.push_back(Step::new(
        E::CommandCallFailed {
            target: target(),
            command_id: "status".into(),
            origin: Origin::Submit,
            cause: "lost".into(),
        },
        "failure",
        |m| {
            m.commands.get_mut("status").unwrap().lifecycle = Life::UncertainTransport {
                cause: "lost".into(),
            };
        },
    ));
    steps.push_back(expected_poll("status", ReplyRule::Poll, "poll"));
    let (_, outcome, rule) = outcomes()
        .into_iter()
        .filter(|(_, outcome, _)| !matches!(outcome, Outcome::NotTaken { .. }))
        .nth(status_index)
        .unwrap();
    steps.push_back(status_answer(
        "status",
        outcome,
        json!({"status_reply": status_index}),
        "status answered",
    ));
    steps.push_back(expected_poll("status", rule, "wire poll policy"));
    steps
}

#[test]
fn interleaved_calls_match_the_model_after_every_event() {
    use crate::session_history::{creates, focus, lists, metadata, ranges};
    let mut labels = outcomes().map(|(label, _, _)| label).to_vec();
    labels.extend_from_slice(REQUIRED);
    let mut reach = ReachTracker::new(&labels);
    let mut status_counts = [0usize; 13];
    hegel::Hegel::new(|case| {
        let wire = case.draw(gs::integers::<usize>().max_value(13));
        let status_index = case.draw(gs::integers::<usize>().max_value(12));
        let turn = case.draw(gs::integers::<u64>()).to_string();
        let retries = case.draw(gs::integers::<u64>().min_value(1).max_value(4));
        let choice = case.draw(gs::integers::<u8>().min_value(1).max_value(15));
        let attempts = case.draw(gs::integers::<u64>().min_value(2).max_value(5));
        let flags = case.draw(gs::integers::<u8>().max_value(15));
        let races = (0..retries)
            .map(|_| PollRace {
                late: case.draw(gs::integers::<u8>().max_value(3)),
                failure_first: case.draw(gs::booleans()),
                status_kind: case.draw(gs::integers::<u8>().max_value(2)),
                pollable_index: case.draw(gs::integers::<usize>().max_value(2)),
            })
            .collect();
        let detach_first = case.draw(gs::booleans());
        let direct_unavailable = case.draw(gs::booleans());
        let settlement = case.draw(gs::integers::<u8>().max_value(2));
        let refusal = case.draw(gs::integers::<u8>().max_value(2));
        let refresh_first = case.draw(gs::booleans());
        let mut queues = vec![
            commands(wire, status_index, turn, races, detach_first),
            approvals(
                choice,
                attempts,
                direct_unavailable,
                settlement,
                refusal,
                refresh_first,
            ),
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
            if let Some(extra) = model.extra_label.take() {
                reach.mark(extra);
            }
            if label == "status answered" {
                status_counts[status_index] += 1;
            }
            if queues[selected].is_empty() {
                queues.swap_remove(selected);
            }
        }
    })
    .settings(campaign_settings("agstui_driving_core", 256))
    .run();
    eprintln!("{reach:?}");
    reach.assert_all_reached();
    eprintln!("status answers in fixture order excluding NotTaken: {status_counts:?}");
    assert!(
        status_counts.iter().all(|&count| count > 0),
        "{status_counts:?}"
    );
}
