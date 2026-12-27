use crate::{
    BodyRangeState, CapabilitiesSlot, CapabilitiesState, DriveEffect as Fx, DriveEvent as E,
    DriveRejection as Reject, PendingCreate, SessionListViewState as View,
    fixtures::{capabilities, create_args, other, refusal, result, target},
    oracle::{COMMAND, LIST, METADATA, Step},
};
use agentstudio_gateway_contract::{
    session_command_wire::{SessionBodyRangeArguments, SessionCommandOutcome as Outcome},
    session_commands_ext_wire::{
        SessionCapabilitiesArguments, SessionCapabilitiesReply, SessionCreateReply,
    },
    session_focus_wire::{SessionFocusArguments, SessionFocusResult},
    session_list_wire::SessionListReply,
};
use std::collections::VecDeque;

pub fn ranges(success: bool) -> VecDeque<Step> {
    let arguments = SessionBodyRangeArguments {
        target: target(),
        command_id: "range".into(),
        request: Default::default(),
    };
    let event = E::RequestBodyRange {
        arguments: arguments.clone(),
    };
    let mut steps = VecDeque::from([
        Step::new(event.clone(), "range", |m| {
            m.ranges.insert(
                "range".into(),
                BodyRangeState::InFlight { target: target() },
            );
        })
        .emits(Fx::ReadBodyRange {
            arguments,
            budget: COMMAND,
        }),
        Step::new(event, "duplicate range", |_| {}).emits(Fx::Rejected(
            Reject::DuplicateBodyRangeId {
                command_id: "range".into(),
            },
        )),
    ]);
    steps.push_back(Step::ignored(
        E::BodyRangeAnswered {
            target: other(),
            result: result("range", Outcome::Read),
        },
        "foreign range",
    ));
    steps.push_back(if success {
        Step::new(
            E::BodyRangeAnswered {
                target: target(),
                result: result("range", Outcome::Read),
            },
            "range ready",
            |m| {
                m.ranges.insert(
                    "range".into(),
                    BodyRangeState::Ready {
                        target: target(),
                        result: result("range", Outcome::Read),
                    },
                );
            },
        )
    } else {
        Step::new(
            E::BodyRangeCallFailed {
                target: target(),
                command_id: "range".into(),
                cause: "offline".into(),
            },
            "range failure",
            |m| {
                m.ranges.insert(
                    "range".into(),
                    BodyRangeState::Failed {
                        target: target(),
                        cause: "offline".into(),
                    },
                );
            },
        )
    });
    steps
}

pub fn creates(success: bool) -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    for attempt in 1..=2 {
        let (event, label) = if attempt == 1 {
            (
                E::CreateSession {
                    arguments: create_args(),
                },
                "create",
            )
        } else {
            (
                E::RetryPendingCreate {
                    operation_id: "new".into(),
                },
                "create retry",
            )
        };
        steps.push_back(
            Step::new(event, label, move |m| {
                m.creates.insert(
                    "new".into(),
                    PendingCreate {
                        operation_id: "new".into(),
                        attempt,
                        in_flight: true,
                        last_error: None,
                        arguments: create_args(),
                    },
                );
            })
            .emits(Fx::CreateSession {
                arguments: create_args(),
                attempt,
                budget: METADATA,
            }),
        );
        if attempt == 1 {
            steps.push_back(Step::new(
                E::SessionCreateCallFailed {
                    operation_id: "new".into(),
                    attempt,
                    cause: "lost".into(),
                },
                "create lost",
                |m| {
                    let p = m.creates.get_mut("new").unwrap();
                    p.in_flight = false;
                    p.last_error = Some("lost".into());
                },
            ));
        }
    }
    steps.push_back(Step::new(
        E::SessionCreateAnswered {
            operation_id: "new".into(),
            attempt: 1,
            reply: refusal(),
        },
        "stale create",
        |_| {},
    ));
    let (reply, label) = if success {
        (
            SessionCreateReply::Created {
                target: target(),
                central_session_id: "c".into(),
                provider_endpoint: target().endpoint,
            },
            "created",
        )
    } else {
        (refusal(), "create refused")
    };
    steps.push_back(Step::new(
        E::SessionCreateAnswered {
            operation_id: "new".into(),
            attempt: 2,
            reply: reply.clone(),
        },
        label,
        move |m| {
            m.creates.clear();
            m.created = Some(reply);
        },
    ));
    steps
}

pub fn metadata() -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    for generation in 1..=2 {
        steps.push_back(
            Step::new(
                E::RequestCapabilities { target: target() },
                "capabilities",
                move |m| {
                    m.capabilities = Some(CapabilitiesSlot {
                        latest_generation: generation,
                        state: CapabilitiesState::Unknown,
                    });
                },
            )
            .emits(Fx::SessionCapabilities {
                arguments: SessionCapabilitiesArguments { target: target() },
                generation,
                budget: METADATA,
            }),
        );
    }
    steps.push_back(Step::ignored(
        E::CapabilitiesCallFailed {
            target: other(),
            generation: 2,
            cause: "other session".into(),
        },
        "foreign capabilities",
    ));
    steps.push_back(Step::new(
        E::CapabilitiesAnswered {
            target: target(),
            generation: 2,
            reply: SessionCapabilitiesReply::Ready {
                capabilities: capabilities(),
            },
        },
        "capabilities ready",
        |m| {
            m.capabilities = Some(CapabilitiesSlot {
                latest_generation: 2,
                state: CapabilitiesState::Ready {
                    generation: 2,
                    capabilities: capabilities(),
                },
            });
        },
    ));
    steps.push_back(Step::new(
        E::CapabilitiesCallFailed {
            target: target(),
            generation: 1,
            cause: "stale".into(),
        },
        "stale capabilities",
        |_| {},
    ));
    steps
}

pub fn lists(timeout: bool, filtered: bool) -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    for generation in 1..=2 {
        steps.push_back(
            Step::new(
                E::RequestSessionList {
                    arguments: Default::default(),
                    now_ms: generation + 30,
                },
                "list",
                move |m| {
                    m.list = Some(View::Loading {
                        generation,
                        started_at_ms: generation + 30,
                    });
                },
            )
            .emits(Fx::ListSessions {
                generation,
                arguments: Default::default(),
                budget: LIST,
            }),
        );
    }
    steps.push_back(Step::new(
        E::SessionListTimedOut { generation: 1 },
        "stale timeout",
        |_| {},
    ));
    steps.push_back(if timeout {
        Step::new(E::SessionListTimedOut { generation: 2 }, "timeout", |m| {
            m.list = Some(View::Error {
                generation: 2,
                message: "session list timed out".into(),
            })
        })
    } else {
        Step::new(
            E::SessionListAnswered {
                generation: 2,
                reply: Ok(SessionListReply {
                    machines: None,
                    workspaces: None,
                    sessions: vec![],
                    partial: true,
                    workspace_filter_applied: Some(filtered),
                }),
            },
            "partial",
            move |m| {
                m.list = Some(View::Loaded {
                    generation: 2,
                    sessions: vec![],
                    partial: true,
                    workspace_filter_applied: Some(filtered),
                });
            },
        )
    });
    steps
}

pub fn focus() -> VecDeque<Step> {
    let mut steps = VecDeque::new();
    for (switch_number, session) in [(1, other()), (2, target())] {
        let arguments = SessionFocusArguments {
            target: session.clone(),
            switch_number,
        };
        steps.push_back(
            Step::new(
                E::FocusSession {
                    target: session.clone(),
                },
                "focus",
                move |m| {
                    m.focus = Some(session);
                    m.ack = None;
                },
            )
            .emits(Fx::FocusSession {
                arguments,
                budget: METADATA,
            }),
        );
    }
    steps.push_back(Step::new(
        E::FocusAnswered {
            switch_number: 1,
            result: Err("old".into()),
        },
        "stale switch",
        |_| {},
    ));
    let result = SessionFocusResult {
        accepted: true,
        current_switch_number: 2,
    };
    steps.push_back(Step::new(
        E::FocusAnswered {
            switch_number: 2,
            result: Ok(result),
        },
        "focused",
        move |m| {
            m.ack = m.focus.as_ref().map(|_| Ok(result));
        },
    ));
    steps
}
