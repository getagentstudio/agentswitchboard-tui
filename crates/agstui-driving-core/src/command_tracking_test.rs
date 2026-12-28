use crate::{
    BodyRangeState, COMMAND_CALL_BUDGET, CommandLifecycle as Life, CommandReplyOrigin as Origin,
    CommandValidationError, DriveEffect as Effect, DriveEvent as Event, DriveRejection as Reject,
    DrivingCore, ValidatedCommandRequest, ValidatedInterruptRequest,
    fixtures::{ReplyRule, interrupt, other, outcomes, prompt, result, status_refusal, target},
};
use agentstudio_gateway_contract::session_command_wire::{
    SessionBodyRangeArguments, SessionCommandOutcome as Outcome, SessionCommandStatusArguments,
    UnknownCommandCause,
};
use serde_json::json;

#[test]
fn submitted_session_actions_carry_their_client_deadline_to_the_backend() {
    use std::time::Duration;

    for (action, seconds) in [
        (json!({"kind":"compactSession"}), 70),
        (json!({"kind":"closeSession"}), 70),
        (json!({"kind":"archiveSession"}), 70),
        (json!({"kind":"sideChat","question":"why?"}), 70),
        (json!({"kind":"closeSideChat","sideChatId":"chat"}), 70),
        (json!({"kind":"forkSession"}), 70),
        (json!({"kind":"renameSession","title":"title"}), 15),
        (json!({"kind":"rewindSession"}), 15),
        (json!({"kind":"resumeQueue"}), 15),
    ] {
        let mut core = DrivingCore::new();
        let wire = json!({"requestId":"command","action":action});
        let request =
            ValidatedCommandRequest::parse(serde_json::from_value(wire).unwrap()).unwrap();
        let effects = core.apply(Event::SubmitSessionAction {
            target: target(),
            request,
        });
        let [Effect::SubmitCommand { arguments, budget }] = effects.as_slice() else {
            panic!("expected a single submission for {action}")
        };
        assert_eq!(arguments.request["action"], action);
        assert_eq!(*budget, Duration::from_secs(seconds), "{action}");
    }
}

#[test]
fn wire_request_is_the_only_source_of_both_ids() {
    for id in [json!(null), json!(""), json!(1), json!(false)] {
        let body = json!({"requestId":id,"action":{"kind":"interruptTurn","targetTurnId":"turn"}})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            ValidatedCommandRequest::parse(body.clone()),
            Err(CommandValidationError::MissingRequestId)
        );
        assert_eq!(
            ValidatedInterruptRequest::parse(body),
            Err(CommandValidationError::MissingRequestId)
        );
    }
    assert_eq!(
        ValidatedCommandRequest::parse(Default::default()),
        Err(CommandValidationError::MissingRequestId)
    );
    for action in [
        json!(null),
        json!({"kind":"stop","targetTurnId":"turn"}),
        json!({"kind":"interruptTurn"}),
        json!({"kind":"interruptTurn","targetTurnId":""}),
        json!({"kind":"interruptTurn","targetTurnId":1}),
    ] {
        assert_eq!(
            ValidatedInterruptRequest::parse(
                json!({"requestId":"i","action":action})
                    .as_object()
                    .unwrap()
                    .clone()
            ),
            Err(CommandValidationError::InvalidInterruptAction)
        );
    }
    let body=json!({"requestId":"i","action":{"kind":"interruptTurn","targetTurnId":"turn"},"extra":true}).as_object().unwrap().clone();
    let request = ValidatedInterruptRequest::parse(body.clone()).unwrap();
    assert_eq!((request.command_id(), request.turn_id()), ("i", "turn"));
    assert_eq!(request.into_arguments(target()).request, body);
}

#[test]
fn ids_are_single_use_and_interrupts_are_guarded_by_full_target_and_turn() {
    let mut core = DrivingCore::new();
    core.apply(prompt("p"));
    core.apply(interrupt(target(), "i", "t"));
    for event in [
        prompt("p"),
        prompt("i"),
        interrupt(other(), "p", "q"),
        interrupt(target(), "i", "t"),
    ] {
        assert!(matches!(
            core.apply(event).as_slice(),
            [Effect::Rejected(Reject::DuplicateCommandId { .. })]
        ));
    }
    assert_eq!(
        core.apply(interrupt(target(), "j", "t")),
        vec![Effect::Rejected(Reject::DuplicateInFlightInterrupt {
            target: target(),
            turn_id: "t".into()
        })]
    );
    for event in [interrupt(other(), "a", "t"), interrupt(target(), "b", "u")] {
        assert!(matches!(
            core.apply(event).as_slice(),
            [Effect::InterruptCommand {
                budget: COMMAND_CALL_BUDGET,
                ..
            }]
        ));
    }
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::Submit,
        result: result("i", Outcome::Cancelled),
    });
    assert!(matches!(
        core.apply(interrupt(target(), "j", "t")).as_slice(),
        [Effect::InterruptCommand { .. }]
    ));
}

fn poll() -> Event {
    Event::PollUnknownCommands { target: target() }
}

fn failed(origin: Origin) -> Event {
    Event::CommandCallFailed {
        target: target(),
        command_id: "p".into(),
        origin,
        cause: "lost".into(),
    }
}

fn status() -> Effect {
    Effect::CheckCommandStatus {
        arguments: SessionCommandStatusArguments {
            target: target(),
            command_id: "p".into(),
        },
        budget: COMMAND_CALL_BUDGET,
    }
}

#[test]
fn all_fourteen_submit_replies_have_distinct_poll_and_settlement_rules() {
    for (_, outcome, rule) in outcomes() {
        let mut core = DrivingCore::new();
        core.apply(prompt("p"));
        let mut reply = result("p", outcome.clone());
        reply.router_reply = Some(json!({"refused":{"detail":"denied"}}));
        reply.returned_text = Some("echo".into());
        core.apply(Event::CommandAnswered {
            target: target(),
            origin: Origin::Submit,
            result: reply.clone(),
        });
        let before = core.commands()["p"].clone();
        assert_eq!(before.lifecycle, Life::Wire(outcome));
        assert_eq!(before.router_reply, reply.router_reply);
        assert_eq!(before.returned_text, reply.returned_text);
        let effects = core.apply(poll());
        if rule == ReplyRule::Poll {
            assert_eq!(effects, vec![status()]);
            assert_eq!(
                core.commands()["p"].lifecycle,
                Life::Wire(Outcome::CheckingStatus)
            );
        } else {
            assert!(effects.is_empty());
        }
        assert!(core.apply(poll()).is_empty());
        let origin = if rule == ReplyRule::Poll || reply.outcome == Outcome::CheckingStatus {
            Origin::StatusCheck
        } else {
            Origin::Submit
        };
        core.apply(failed(origin));
        if rule == ReplyRule::Terminal {
            core.apply(Event::CommandAnswered {
                target: target(),
                origin: Origin::Submit,
                result: result("p", Outcome::Waiting),
            });
            assert_eq!(core.commands()["p"], before);
        } else {
            assert_eq!(
                core.commands()["p"].lifecycle,
                Life::UncertainTransport {
                    cause: "lost".into()
                }
            );
        }
        assert!(matches!(
            core.apply(prompt("p")).as_slice(),
            [Effect::Rejected(Reject::DuplicateCommandId { .. })]
        ));
    }
}

#[test]
fn lost_submit_and_refused_status_keep_draft_until_a_definitive_answer() {
    let mut core = DrivingCore::new();
    core.apply(prompt("p"));
    core.apply(failed(Origin::Submit));
    assert_eq!(core.apply(poll()), vec![status()]);
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::StatusCheck,
        result: result("p", status_refusal()),
    });
    assert!(
        matches!(&core.commands()["p"].lifecycle,Life::UncertainTransport{cause} if cause.contains("NoRoom"))
    );
    assert_eq!(core.commands()["p"].returned_text.as_deref(), Some("draft"));
    assert_eq!(core.apply(poll()), vec![status()]);
    core.apply(Event::CommandAnswered {
        target: other(),
        origin: Origin::StatusCheck,
        result: result("p", Outcome::Cancelled),
    });
    assert_eq!(
        core.commands()["p"].lifecycle,
        Life::Wire(Outcome::CheckingStatus)
    );
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::StatusCheck,
        result: result("p", Outcome::UnknownCommand),
    });
    assert_eq!(
        core.commands()["p"].lifecycle,
        Life::Wire(Outcome::UnknownCommand)
    );
    assert_eq!(core.commands()["p"].returned_text.as_deref(), Some("draft"));
    assert_eq!(core.apply(poll()), vec![status()]);
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::StatusCheck,
        result: result("p", Outcome::OnRecord { receipt: 9 }),
    });
    assert!(core.apply(poll()).is_empty());
}

#[test]
fn only_the_owning_target_can_finish_an_active_range() {
    let mut core = DrivingCore::new();
    let read = Event::RequestBodyRange {
        arguments: SessionBodyRangeArguments {
            target: target(),
            command_id: "read".into(),
            request: Default::default(),
        },
    };
    core.apply(read.clone());
    assert_eq!(
        core.apply(read.clone()),
        vec![Effect::Rejected(Reject::DuplicateBodyRangeId {
            command_id: "read".into()
        })]
    );
    core.apply(Event::BodyRangeAnswered {
        target: other(),
        result: result("read", Outcome::Read),
    });
    assert_eq!(
        core.body_ranges()["read"],
        BodyRangeState::InFlight { target: target() }
    );
    let fail = Event::BodyRangeCallFailed {
        target: target(),
        command_id: "read".into(),
        cause: "lost".into(),
    };
    core.apply(fail.clone());
    assert_eq!(
        core.body_ranges()["read"],
        BodyRangeState::Failed {
            target: target(),
            cause: "lost".into()
        }
    );
    core.apply(read);
    let mut reply = result("read", Outcome::Read);
    reply.router_reply = Some(json!("range data"));
    core.apply(Event::BodyRangeAnswered {
        target: target(),
        result: reply.clone(),
    });
    core.apply(fail);
    assert_eq!(
        core.body_ranges()["read"],
        BodyRangeState::Ready {
            target: target(),
            result: reply
        }
    );
}

#[test]
fn poll_batches_uncertain_prompts_and_interrupts_for_only_one_target() {
    let mut core = DrivingCore::new();
    core.apply(prompt("p"));
    core.apply(interrupt(target(), "i", "turn"));
    core.apply(interrupt(other(), "j", "turn"));
    for (session, id) in [(target(), "p"), (target(), "i"), (other(), "j")] {
        core.apply(Event::CommandCallFailed {
            target: session,
            command_id: id.into(),
            origin: Origin::Submit,
            cause: "offline".into(),
        });
    }
    assert!(matches!(
        core.apply(interrupt(target(), "again", "turn")).as_slice(),
        [Effect::Rejected(Reject::DuplicateInFlightInterrupt { .. })]
    ));
    assert_eq!(
        core.apply(poll()),
        vec![
            Effect::CheckCommandStatus {
                arguments: SessionCommandStatusArguments {
                    target: target(),
                    command_id: "i".into()
                },
                budget: COMMAND_CALL_BUDGET
            },
            status()
        ]
    );
    assert!(core.apply(poll()).is_empty());
    assert!(matches!(
        core.commands()["j"].lifecycle,
        Life::UncertainTransport { .. }
    ));
    core.apply(Event::CommandCallFailed {
        target: target(),
        command_id: "i".into(),
        origin: Origin::StatusCheck,
        cause: "deadline".into(),
    });
    assert!(
        matches!(core.apply(poll()).as_slice(),[Effect::CheckCommandStatus{arguments,..}] if arguments.command_id=="i")
    );
}

fn polling_prompt() -> DrivingCore {
    let mut core = DrivingCore::new();
    core.apply(prompt("p"));
    core.apply(failed(Origin::Submit));
    assert_eq!(core.apply(poll()), vec![status()]);
    assert_eq!(
        core.commands()["p"].lifecycle,
        Life::Wire(Outcome::CheckingStatus)
    );
    core
}

#[test]
fn status_check_answer_settles_or_requeues_a_polled_command() {
    let mut core = polling_prompt();
    let mut recorded = result("p", Outcome::OnRecord { receipt: 9 });
    recorded.router_reply = Some(json!({"receipt": 9}));
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::StatusCheck,
        result: recorded,
    });
    assert_eq!(
        core.commands()["p"].lifecycle,
        Life::Wire(Outcome::OnRecord { receipt: 9 })
    );
    assert_eq!(
        core.commands()["p"].router_reply,
        Some(json!({"receipt": 9}))
    );
    assert_eq!(core.commands()["p"].returned_text.as_deref(), Some("draft"));
    assert!(core.apply(poll()).is_empty());

    let mut core = polling_prompt();
    let unknown = Outcome::Unknown {
        cause: UnknownCommandCause::LinkDropped,
    };
    let mut dropped = result("p", unknown.clone());
    dropped.router_reply = Some(json!({"cause": "dropped"}));
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::StatusCheck,
        result: dropped,
    });
    assert_eq!(core.commands()["p"].lifecycle, Life::Wire(unknown));
    assert_eq!(
        core.commands()["p"].router_reply,
        Some(json!({"cause": "dropped"}))
    );
    assert_eq!(core.apply(poll()), vec![status()]);
    assert_eq!(
        core.commands()["p"].lifecycle,
        Life::Wire(Outcome::CheckingStatus)
    );
}

#[test]
fn late_submit_failure_cannot_restart_an_active_poll() {
    let mut core = polling_prompt();
    let checking = core.commands()["p"].clone();
    core.apply(failed(Origin::Submit));
    assert!(core.apply(poll()).is_empty());
    assert_eq!(core.commands()["p"], checking);

    core.apply(failed(Origin::StatusCheck));
    assert_eq!(core.commands()["p"].returned_text.as_deref(), Some("draft"));
    assert_eq!(core.apply(poll()), vec![status()]);
}

#[test]
fn late_submit_without_a_definitive_result_cannot_replace_poll_or_draft() {
    for (name, outcome, _) in outcomes() {
        if matches!(
            outcome,
            Outcome::OnRecord { .. }
                | Outcome::NotAdmitted
                | Outcome::Refused { .. }
                | Outcome::Cancelled
                | Outcome::Read
        ) {
            continue;
        }
        let mut core = polling_prompt();
        let checking = core.commands()["p"].clone();
        let mut reply = result("p", outcome);
        reply.returned_text = Some("stale".into());
        reply.router_reply = Some(json!("stale"));
        core.apply(Event::CommandAnswered {
            target: target(),
            origin: Origin::Submit,
            result: reply,
        });
        assert_eq!(core.commands()["p"], checking, "{name}");
        assert!(core.apply(poll()).is_empty(), "{name}");
    }
}

#[test]
fn definitive_submit_settles_even_during_a_poll() {
    for (name, outcome, _) in outcomes() {
        if !matches!(
            outcome,
            Outcome::OnRecord { .. }
                | Outcome::NotAdmitted
                | Outcome::Refused { .. }
                | Outcome::Cancelled
                | Outcome::Read
        ) {
            continue;
        }
        let mut core = polling_prompt();
        let mut reply = result("p", outcome.clone());
        reply.router_reply = Some(json!({"receipt": 42}));
        core.apply(Event::CommandAnswered {
            target: target(),
            origin: Origin::Submit,
            result: reply,
        });
        core.apply(failed(Origin::StatusCheck));
        assert_eq!(
            core.commands()["p"].lifecycle,
            Life::Wire(outcome),
            "{name}"
        );
        assert_eq!(
            core.commands()["p"].router_reply,
            Some(json!({"receipt": 42}))
        );
        assert!(core.apply(poll()).is_empty());
    }
}

#[test]
fn status_failure_requires_an_active_check() {
    let mut core = DrivingCore::new();
    core.apply(prompt("p"));
    core.apply(failed(Origin::StatusCheck));
    assert_eq!(core.commands()["p"].lifecycle, Life::Submitting);
    assert!(core.apply(poll()).is_empty());
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::Submit,
        result: result("p", Outcome::Waiting),
    });
    core.apply(failed(Origin::StatusCheck));
    assert_eq!(core.commands()["p"].lifecycle, Life::Wire(Outcome::Waiting));
}

#[test]
fn premature_status_reply_cannot_settle_a_submitting_command() {
    let mut core = DrivingCore::new();
    core.apply(prompt("p"));
    let before = core.commands()["p"].clone();
    core.apply(Event::CommandAnswered {
        target: target(),
        origin: Origin::StatusCheck,
        result: result("p", Outcome::OnRecord { receipt: 5 }),
    });
    assert_eq!(core.commands()["p"], before);
}

#[test]
fn confirmed_pull_back_retains_only_complete_text_on_submit_or_status_check() {
    let id = "01900000-0000-7000-8000-000000000002";
    let request = ValidatedCommandRequest::parse(
        json!({"requestId":id,"action":{
            "kind":"pullBackQueued","targetRequestId":"01900000-0000-7000-8000-000000000001",
            "expectedVersion":7
        }})
        .as_object()
        .unwrap()
        .clone(),
    )
    .unwrap();
    for origin in [Origin::Submit, Origin::StatusCheck] {
        for (parts, expected) in [
            (json!([]), None),
            (json!([{"kind":"text","text":""}]), None),
            (
                json!([{"kind":"text","text":"partial"},{"kind":"byReference","preview":"rest"}]),
                None,
            ),
            (json!([{"kind":"text","text":42}]), None),
            (
                json!([{"kind":"text","text":"draft"},{"kind":"attachment","attachmentId":id,"mediaType":"image/png","name":"photo.png","bytes":18}]),
                Some("draft"),
            ),
            (
                json!([{"kind":"text","text":"first "},{"kind":"text","text":"second\n"}]),
                Some("first second\n"),
            ),
        ] {
            let mut core = DrivingCore::new();
            core.apply(Event::SubmitSessionAction {
                target: target(),
                request: request.clone(),
            });
            if origin == Origin::StatusCheck {
                core.apply(Event::CommandAnswered {
                    target: target(),
                    origin: Origin::Submit,
                    result: result(
                        id,
                        Outcome::Unknown {
                            cause: UnknownCommandCause::LinkDropped,
                        },
                    ),
                });
                assert!(core.commands()[id].returned_text.is_none());
                assert!(matches!(core.apply(poll()).as_slice(),
                    [Effect::CheckCommandStatus { arguments, .. }] if arguments.command_id == id));
            }
            let mut reply = result(id, Outcome::OnRecord { receipt: 9 });
            reply.router_reply = Some(json!({"ending":{
                "kind":"queueChanged","change":{"kind":"pulledBack","parts":parts}
            }}));
            core.apply(Event::CommandAnswered {
                target: target(),
                origin,
                result: reply,
            });

            let command = &core.commands()[id];
            assert_eq!(command.kind, crate::CommandKind::PullBack);
            assert_eq!(
                command.returned_text.as_deref(),
                expected,
                "{origin:?} {parts}"
            );
        }
    }
}
