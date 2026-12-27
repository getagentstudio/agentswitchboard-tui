use crate::{
    CapabilitiesState, DriveEffect as Effect, DriveEvent as Event, DriveRejection as Reject,
    DrivingCore, METADATA_CALL_BUDGET, SessionListViewState as View,
    fixtures::{capabilities, create_args, decision, other, prompt, refusal, target},
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::{SessionCapabilitiesReply, SessionCreateReply},
    session_focus_wire::SessionFocusResult,
    session_list_wire::SessionListReply,
};

#[test]
fn create_can_only_retry_an_unknown_call_and_ignores_late_attempts() {
    for reply in [
        refusal(),
        SessionCreateReply::Created {
            target: target(),
            central_session_id: "c".into(),
            provider_endpoint: target().endpoint,
        },
    ] {
        let mut core = DrivingCore::new();
        let create = Event::CreateSession {
            arguments: create_args(),
        };
        core.apply(create.clone());
        assert!(matches!(
            core.apply(create).as_slice(),
            [Effect::Rejected(Reject::CreateAlreadyInFlight { .. })]
        ));
        let mut changed = create_args();
        changed.mode = "other".into();
        assert!(matches!(
            core.apply(Event::CreateSession { arguments: changed })
                .as_slice(),
            [Effect::Rejected(Reject::PendingCreateConflict { .. })]
        ));
        let failed = Event::SessionCreateCallFailed {
            operation_id: "new".into(),
            attempt: 1,
            cause: "lost".into(),
        };
        core.apply(failed.clone());
        assert!(!core.pending_creates()["new"].in_flight);
        let retry = Event::RetryPendingCreate {
            operation_id: "new".into(),
        };
        assert_eq!(
            core.apply(retry.clone()),
            vec![Effect::CreateSession {
                arguments: create_args(),
                attempt: 2,
                budget: METADATA_CALL_BUDGET
            }]
        );
        core.apply(failed);
        core.apply(Event::SessionCreateAnswered {
            operation_id: "new".into(),
            attempt: 1,
            reply: refusal(),
        });
        assert!(core.pending_creates()["new"].in_flight);
        core.apply(Event::SessionCreateAnswered {
            operation_id: "new".into(),
            attempt: 2,
            reply: reply.clone(),
        });
        assert!(core.pending_creates().is_empty());
        assert_eq!(core.create_result("new"), Some(&reply));
        assert!(matches!(
            core.apply(retry).as_slice(),
            [Effect::Rejected(Reject::NoPendingCreate { .. })]
        ));
    }
}

#[test]
fn newer_session_list_preserves_partial_and_filter_status() {
    let mut core = DrivingCore::new();
    for now_ms in [23, 24] {
        core.apply(Event::RequestSessionList {
            arguments: Default::default(),
            now_ms,
        });
    }
    let reply = Ok(SessionListReply {
        machines: None,
        workspaces: None,
        sessions: vec![],
        partial: true,
        workspace_filter_applied: Some(false),
    });
    core.apply(Event::SessionListTimedOut { generation: 1 });
    core.apply(Event::SessionListAnswered {
        generation: 1,
        reply: reply.clone(),
    });
    assert_eq!(
        core.session_list(),
        &View::Loading {
            generation: 2,
            started_at_ms: 24
        }
    );
    core.apply(Event::SessionListAnswered {
        generation: 2,
        reply,
    });
    core.apply(Event::SessionListTimedOut { generation: 2 });
    assert_eq!(
        core.session_list(),
        &View::Loaded {
            generation: 2,
            sessions: vec![],
            partial: true,
            workspace_filter_applied: Some(false)
        }
    );
    core.apply(Event::RequestSessionList {
        arguments: Default::default(),
        now_ms: 25,
    });
    core.apply(Event::SessionListTimedOut { generation: 3 });
    assert!(matches!(
        core.session_list(),
        View::Error { generation: 3, .. }
    ));
}

#[test]
fn capability_generations_never_cross_endpoints() {
    let mut core = DrivingCore::new();
    for session in [target(), other(), target()] {
        core.apply(Event::RequestCapabilities { target: session });
    }
    core.apply(Event::CapabilitiesAnswered {
        target: target(),
        generation: 2,
        reply: SessionCapabilitiesReply::Ready {
            capabilities: capabilities(),
        },
    });
    core.apply(Event::CapabilitiesAnswered {
        target: target(),
        generation: 1,
        reply: SessionCapabilitiesReply::Unavailable {
            reason: "old".into(),
        },
    });
    for session in [other(), target()] {
        core.apply(Event::CapabilitiesCallFailed {
            target: session,
            generation: 1,
            cause: "offline".into(),
        });
    }
    assert_eq!(
        core.capabilities(&target()).unwrap().state,
        CapabilitiesState::Ready {
            generation: 2,
            capabilities: capabilities()
        }
    );
    assert_eq!(
        core.capabilities(&other()).unwrap().state,
        CapabilitiesState::Unavailable {
            generation: 1,
            reason: "offline".into()
        }
    );
}

#[test]
fn only_the_current_focus_answer_advances_the_next_switch() {
    let mut core = DrivingCore::new();
    let rejected = |switch_number, current_switch_number| Event::FocusAnswered {
        switch_number,
        result: Ok(SessionFocusResult {
            accepted: false,
            current_switch_number,
        }),
    };
    core.apply(Event::FocusSession { target: target() });
    core.apply(rejected(1, 2));
    core.apply(rejected(1, 90));
    assert!(
        matches!(core.apply(Event::FocusSession {target: other()}).as_slice(),
        [Effect::FocusSession {arguments, ..}] if arguments.switch_number == 3)
    );
    core.apply(rejected(1, 100));
    assert!(core.focus_result().is_none());
    assert_eq!(core.active_focus(), Some(&other()));
    assert!(
        matches!(core.apply(Event::FocusSession {target: target()}).as_slice(),
        [Effect::FocusSession {arguments, ..}] if arguments.switch_number == 4)
    );
    core.apply(rejected(4, u64::MAX));
    assert!(
        core.apply(Event::FocusSession { target: other() })
            .is_empty()
    );
}

#[test]
fn detach_preserves_pending_work_and_late_focus_cannot_reactivate_it() {
    let mut core = DrivingCore::new();
    for (target, number) in [(other(), 1), (target(), 2)] {
        assert!(
            matches!(core.apply(Event::FocusSession{target}).as_slice(),[Effect::FocusSession{arguments,..}] if arguments.switch_number==number)
        );
    }
    core.apply(Event::FocusAnswered {
        switch_number: 1,
        result: Err("old".into()),
    });
    assert!(core.focus_result().is_none());
    core.apply(Event::FocusAnswered {
        switch_number: 2,
        result: Ok(SessionFocusResult {
            accepted: true,
            current_switch_number: 2,
        }),
    });
    core.apply(prompt("p"));
    core.apply(decision(1));
    core.apply(Event::CreateSession {
        arguments: create_args(),
    });
    let before = (
        core.pending_decisions().clone(),
        core.pending_creates().clone(),
    );
    core.apply(Event::SessionDetached { target: other() });
    assert_eq!(core.active_focus(), Some(&target()));
    assert!(!core.commands()["p"].detached_reconciling);
    core.apply(Event::SessionDetached { target: target() });
    core.apply(Event::FocusAnswered {
        switch_number: 2,
        result: Err("late".into()),
    });
    assert_eq!(core.active_focus(), None);
    assert!(core.focus_result().is_none());
    assert!(core.commands()["p"].detached_reconciling);
    assert_eq!(core.commands()["p"].returned_text.as_deref(), Some("draft"));
    assert_eq!(core.pending_decisions(), &before.0);
    assert_eq!(core.pending_creates(), &before.1);
}
