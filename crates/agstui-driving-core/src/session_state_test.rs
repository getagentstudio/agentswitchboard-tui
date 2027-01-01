use crate::{
    CapabilitiesState, DriveEffect as Effect, DriveEvent as Event, DriveRejection as Reject,
    DrivingCore, METADATA_CALL_BUDGET, SessionListViewState as View,
    fixtures::{capabilities, create_args, decision, other, prompt, refusal, target},
};
use agentstudio_gateway_contract::{
    session_commands_ext_wire::SessionCreateReply, session_focus_wire::SessionFocusResult,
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
        reply: Ok(capabilities()),
    });
    core.apply(Event::CapabilitiesAnswered {
        target: target(),
        generation: 1,
        reply: Err("old".into()),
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

#[test]
fn directory_state_machine_hegel_properties() {
    use crate::DirectoryState as State;
    use agentstudio_gateway_contract::session_list_wire::{
        DirectoryRead, ListedSession, SessionListArguments,
    };
    use agentstudio_link_core::LinkClock;
    use agentstudio_test_support::{ManualLinkClock, ReachTracker, campaign_settings};
    use hegel::generators as gs;
    let mut reached = ReachTracker::new(&[
        "loading",
        "partial",
        "complete",
        "stale",
        "stale partial",
        "failed",
        "superseded",
        "race",
        "recovered",
        "legacy",
        "cached",
        "await initial",
        "catchup",
        "membership",
        "timeout",
        "explicit error",
        "complete catchup",
        "truncated catchup",
        "truncated catchup unchanged",
    ]);
    hegel::Hegel::new(|tc| {
        let clock = ManualLinkClock::new();
        let mut core = DrivingCore::new();
        let mut expected = State::Loading;
        let mut generation = 0;
        let mut rows = Vec::<ListedSession>::new();
        for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(24)) {
            let mode = tc.draw(gs::sampled_from(vec![
                None,
                Some(DirectoryRead::Cached),
                Some(DirectoryRead::AwaitInitial),
                Some(DirectoryRead::Catchup),
                Some(DirectoryRead::Membership),
            ]));
            let previous = expected;
            let overlap = tc.draw(gs::booleans());
            for _ in 0..=usize::from(overlap) {
                clock.advance(std::time::Duration::from_millis(
                    tc.draw(gs::integers::<u32>()).into(),
                ));
                generation += 1;
                let arguments = SessionListArguments {
                    directory_read: mode,
                    ..Default::default()
                };
                let effect = core.apply(Event::RequestSessionList {
                    arguments: arguments.clone(),
                    now_ms: clock.now_unix_ms(),
                });
                assert_eq!(
                    effect,
                    vec![Effect::ListSessions {
                        arguments,
                        generation,
                        budget: crate::SESSION_LIST_CALL_BUDGET
                    }]
                );
                if matches!(expected, State::Loading | State::Failed) {
                    assert_eq!(core.directory_state(), State::Loading);
                    reached.mark("loading");
                } else {
                    assert!(
                        matches!(core.session_list(),View::Loaded{sessions,..} if sessions==&rows)
                    );
                }
            }
            let incoming = if !rows.is_empty() && tc.draw(gs::booleans()) {
                rows.clone()
            } else {
                let mut drawn = Vec::new();
                for machine in ["local", "remote"] {
                    let row = ListedSession {
                        machine_id: machine.into(),
                        session_id: "same".into(),
                        title: generation.to_string(),
                        session_state: Some("active".into()),
                        registered_at_ms: Some(clock.now_unix_ms()),
                        endpoint: Some(target().endpoint),
                        machine_label: None,
                        workspace_id: None,
                    };
                    if tc.draw(gs::booleans()) {
                        drawn.push(row);
                    }
                }
                drawn
            };
            let unchanged_non_empty = !rows.is_empty() && incoming == rows;
            let changed = tc.draw(gs::booleans()).then(|| ListedSession {
                machine_id: "local".into(),
                session_id: "same".into(),
                title: "confirmed".into(),
                session_state: Some(
                    if tc.draw(gs::booleans()) {
                        "ended"
                    } else {
                        "active"
                    }
                    .into(),
                ),
                registered_at_ms: Some(clock.now_unix_ms()),
                endpoint: Some(target().endpoint),
                machine_label: None,
                workspace_id: None,
            });
            let had_changed = changed.is_some();
            if let Some(row) = changed.clone() {
                core.upsert_session(row.clone());
                rows.retain(|r| r.machine_id != "local");
                rows.insert(0, row);
            }
            let saved = core.session_list().clone();
            // This is the gateway's merged directory, including any unseen tail.
            let was_complete = matches!(
                previous,
                State::Complete | State::Stale { was_complete: true }
            );
            let preserves_complete = mode == Some(DirectoryRead::Catchup) && was_complete;
            let partial = tc.draw(gs::booleans());
            let truncated_warm_catchup = preserves_complete && partial;
            let reply = SessionListReply {
                machines: None,
                workspaces: None,
                sessions: incoming.clone(),
                partial,
                workspace_filter_applied: None,
            };
            if overlap {
                core.apply(Event::SessionListAnswered {
                    generation: generation - 1,
                    reply: Ok(reply.clone()),
                });
                assert_eq!(core.session_list(), &saved);
                reached.mark("superseded");
            }
            let success = tc.draw(gs::booleans());
            let timeout = tc.draw(gs::booleans());
            if success {
                core.apply(Event::SessionListAnswered {
                    generation,
                    reply: Ok(reply),
                });
                rows = incoming;
                if let Some(row) = changed {
                    rows.retain(|r| r.machine_id != "local");
                    rows.insert(0, row);
                }
                expected = if truncated_warm_catchup {
                    State::Stale { was_complete: true }
                } else if partial {
                    State::Partial
                } else {
                    State::Complete
                };
            } else {
                let failure = if timeout {
                    Event::SessionListTimedOut { generation }
                } else {
                    Event::SessionListAnswered {
                        generation,
                        reply: Err("offline".into()),
                    }
                };
                core.apply(failure);
                if (mode.is_some() || changed.is_some()) && !rows.is_empty() {
                    expected = State::Stale { was_complete };
                } else {
                    expected = State::Failed;
                    rows.clear();
                }
            }
            assert_eq!(core.directory_state(), expected);
            match core.session_list() {
                View::Loaded { sessions, .. } => assert_eq!(sessions, &rows),
                View::Error {
                    generation: failed,
                    message,
                } => {
                    assert_eq!(*failed, generation);
                    assert_eq!(
                        message,
                        if timeout {
                            "session list timed out"
                        } else {
                            "offline"
                        }
                    );
                }
                _ => panic!("request did not settle"),
            }
            assert_eq!(
                core.accepted_directory_read(generation),
                success && !truncated_warm_catchup
            );
            assert_eq!(
                core.applied_truncated_catchup(generation),
                (success && truncated_warm_catchup)
                    || (!success && expected == State::Stale { was_complete: true })
            );
            reached.mark(match mode {
                None => "legacy",
                Some(DirectoryRead::Cached) => "cached",
                Some(DirectoryRead::AwaitInitial) => "await initial",
                Some(DirectoryRead::Catchup) => "catchup",
                Some(DirectoryRead::Membership) => "membership",
            });
            if !success {
                reached.mark(if timeout { "timeout" } else { "explicit error" });
            }
            if success && preserves_complete {
                if partial {
                    if unchanged_non_empty && !had_changed {
                        reached.mark("truncated catchup unchanged");
                    }
                    reached.mark("truncated catchup");
                } else {
                    reached.mark("complete catchup");
                }
            }
            let saved = core.session_list().clone();
            core.apply(Event::SessionListTimedOut { generation });
            assert_eq!(core.session_list(), &saved);
            match (previous, expected) {
                (State::Loading, State::Partial) => reached.mark("partial"),
                (State::Partial, State::Complete) => reached.mark("complete"),
                (State::Complete, State::Stale { was_complete: true }) => reached.mark("stale"),
                (
                    State::Partial,
                    State::Stale {
                        was_complete: false,
                    },
                ) => reached.mark("stale partial"),
                (State::Stale { .. }, State::Failed) => reached.mark("failed"),
                (State::Failed, State::Complete) => reached.mark("recovered"),
                _ => {}
            }
            if rows.iter().any(|r| r.title == "confirmed")
                && matches!(expected, State::Complete | State::Partial)
            {
                reached.mark("race");
            }
        }
    })
    .settings(campaign_settings("session directory lifecycle", 1000))
    .run();
    eprintln!("{reached:?}");
    reached.assert_all_reached();
}
