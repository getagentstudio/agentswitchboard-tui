use super::{
    Answer, DecisionKey, NAME, PendingDecision, ScreenSnapshot, active, approval, fixture_for, text,
};
use agentstudio_gateway_contract::{
    observation_records::{
        Cursor, EndReason, OrderedRecord, QueuePauseReason, SessionObservation, TranscriptEvent,
    },
    session_focus_wire::SessionFocusResult,
    session_read_wire::ReadPageReply,
};
use agstui_driving_core::{ApprovalListState, DriveEffect, DriveEvent, DrivingCore};
use agstui_projection::SessionProjection;
use serde_json::json;

#[test]
fn paused_dialog_consumes_actions_navigation_and_edits_but_allows_dismissal() {
    use opencode_plugin_abi::interact::Handled;
    for state in ["absent", "paused", "refreshing"] {
        let fixture = fixture_for(approval(true));
        fixture.view(NAME, (120, 36));
        {
            let mut screen = fixture.screen.lock().unwrap();
            match state {
                "absent" => screen.active = None,
                "paused" => screen.active.as_mut().unwrap().transcript_ready = false,
                _ => {
                    screen
                        .active
                        .as_mut()
                        .unwrap()
                        .approvals
                        .as_mut()
                        .unwrap()
                        .latest_generation += 1
                }
            }
        }
        for key in [
            "a", "w", "d", "r", "enter", "space", "1", "2", "3", "4", "5", "6", "7", "8", "9",
            "tab", "left", "right", "j", "k", "home", "end", "up", "down", "pageup", "pagedown",
        ] {
            assert_eq!(fixture.key(NAME, key), Handled::Consume, "{state}: {key}");
        }
        for kind in ["change", "submit"] {
            assert_eq!(
                fixture.event(NAME, json!({"type":kind,"node":"answer","text":"stale"})),
                Handled::Consume
            );
        }
        for key in ["esc", "escape"] {
            assert_eq!(fixture.key(NAME, key), Handled::Pass);
        }
        assert_eq!(
            fixture.event(NAME, json!({"type":"closed","surface":NAME})),
            Handled::Pass
        );
        assert!(fixture.actions.try_recv().is_err());
    }
}

/// Catches an earlier Allow sent again for a request whose words changed and were not read.
#[test]
fn an_earlier_allow_is_sent_again_only_for_a_request_read_to_its_end() {
    let offer = |word: &str| {
        serde_json::from_value(json!({
            "kind":"providerApproval","requestId":"r","title":"Read",
            "subject":format!("{word}\n").repeat(40),
            "options":[
                {"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false},
                {"id":3,"effect":"decline","label":"No","lasts":"thisRequest","allowAlways":false}
            ]
        }))
        .unwrap()
    };
    for (option_id, waits) in [(1, true), (3, false)] {
        let fixture = fixture_for(offer("first"));
        fixture.view(NAME, (48, 24));
        fixture.key(NAME, "end");
        fixture.view(NAME, (48, 24));
        {
            let mut screen = fixture.screen.lock().unwrap();
            let session = screen.active.as_mut().unwrap();
            session.pending.push(PendingDecision {
                key: DecisionKey {
                    target: active().target,
                    request_id: "r".into(),
                },
                operation_id: "earlier".into(),
                answer: Answer::Approval { option_id },
                attempt: 1,
                in_flight: false,
                last_error: None,
            });
        }
        assert!(text(&fixture.view(NAME, (48, 24))).contains("Retry decision"));
        {
            let mut screen = fixture.screen.lock().unwrap();
            let session = screen.active.as_mut().unwrap();
            session.approvals.as_mut().unwrap().state = ApprovalListState::Ready {
                generation: 1,
                items: vec![offer("second")].into(),
            };
        }
        let frame = text(&fixture.view(NAME, (48, 24)));
        assert_eq!(frame.contains("Retry decision ·"), waits, "{frame}");
        fixture.tap_and_confirm(NAME, "retry");
        assert_eq!(fixture.actions.try_recv().is_err(), waits);
        fixture.key(NAME, "end");
        fixture.view(NAME, (48, 24));
        fixture.tap_and_confirm(NAME, "retry");
        assert!(matches!(
            fixture.actions.try_recv(),
            Ok(crate::PluginAction::RetryPendingDecision(_))
        ));
    }
}

fn projection(fresh: bool) -> SessionProjection {
    let target = active().target;
    let (mut p, ticket, _) =
        SessionProjection::open(target.clone(), 1, Default::default()).unwrap();
    if fresh {
        let page = serde_json::from_value(json!({
            "messages":[],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"},
            "pinId":"test","asOf":{"kind":"savedHistory","historyId":"h","event":"0"}
        }))
        .unwrap();
        p.publish(ticket, ReadPageReply::Ok { target, page })
            .unwrap();
    }
    p
}

#[test]
fn focus_without_projection_fails_closed_and_link_loss_retains_the_queue() {
    let mut core = DrivingCore::new();
    let effects = core.apply(DriveEvent::FocusSession {
        target: active().target,
    });
    let [DriveEffect::FocusSession { arguments, .. }] = effects.as_slice() else {
        panic!()
    };
    core.apply(DriveEvent::FocusAnswered {
        switch_number: arguments.switch_number,
        result: Ok(SessionFocusResult {
            accepted: true,
            current_switch_number: arguments.switch_number,
        }),
    });
    let mut screen = ScreenSnapshot::from_core(&core);
    assert!(screen.active.as_ref().unwrap().approvals_paused());
    let mut p = projection(true);
    let entry=serde_json::from_value(json!({"entryId":"01900000-0000-7000-8000-000000000001","version":7,"order":1,"state":"paused","preview":"draft"})).unwrap();
    p.apply_observation(
        1,
        SessionObservation::Live {
            cursor: Cursor {
                epoch: 1,
                sequence: 1,
            },
            record: OrderedRecord {
                sequence: 1,
                event: TranscriptEvent::QueueSnapshot {
                    unreadable_waiting: None,
                    entries: vec![entry],
                    paused: Some(QueuePauseReason::Unspecified),
                },
            },
        },
    )
    .unwrap();
    screen.apply_projection(&p);
    assert!(!screen.active.as_ref().unwrap().approvals_paused());
    p.apply_observation(1, SessionObservation::Ended(EndReason::Lost))
        .unwrap();
    screen.apply_projection(&p);
    let session = screen.active.unwrap();
    assert!(session.approvals_paused());
    assert_eq!(session.waiting_prompts[0].preview, "draft");
    assert_eq!(session.queue_paused, Some(QueuePauseReason::Unspecified));
}

#[test]
fn stale_keyboard_events_and_retries_are_blocked_before_repaint() {
    for trigger in ["refresh", "gap", "lost", "initial", "reconnect"] {
        for retry in [false, true] {
            let fixture = fixture_for(approval(true));
            if retry {
                fixture
                    .screen
                    .lock()
                    .unwrap()
                    .active
                    .as_mut()
                    .unwrap()
                    .pending
                    .push(PendingDecision {
                        key: DecisionKey {
                            target: active().target,
                            request_id: "r".into(),
                        },
                        operation_id: "op".into(),
                        answer: Answer::Approval { option_id: 1 },
                        attempt: 1,
                        in_flight: false,
                        last_error: None,
                    });
            }
            let frame = || text(&fixture.view(NAME, (120, 36)));
            let original = frame();
            assert!(original.contains(if retry {
                "Retry decision"
            } else {
                "Allow once"
            }));
            {
                let mut screen = fixture.screen.lock().unwrap();
                match trigger {
                    "refresh" => {
                        screen
                            .active
                            .as_mut()
                            .unwrap()
                            .approvals
                            .as_mut()
                            .unwrap()
                            .latest_generation += 1
                    }
                    "reconnect" => screen
                        .active
                        .as_mut()
                        .unwrap()
                        .connection
                        .lose(0, agstui_driving_core::LossCause::Link),
                    "initial" => screen.apply_projection(&projection(false)),
                    _ => {
                        let mut p = projection(true);
                        let reason = if trigger == "lost" {
                            EndReason::Lost
                        } else {
                            EndReason::StartAgain
                        };
                        p.apply_observation(1, SessionObservation::Ended(reason))
                            .unwrap();
                        screen.apply_projection(&p);
                        screen
                            .active
                            .as_mut()
                            .unwrap()
                            .connection
                            .lose(0, agstui_driving_core::LossCause::Link);
                    }
                }
            }
            for choice in ["once", "always", "decline", "retry"] {
                fixture.tap_and_confirm(NAME, choice);
            }
            assert!(fixture.actions.try_recv().is_err());
            let paused = frame();
            assert!(paused.contains(if trigger == "refresh" {
                "Refreshing approvals"
            } else if trigger == "initial" {
                "Loading approvals..."
            } else {
                "The connection is lost."
            }));
            assert!(!paused.contains("Retry decision"));
            for key in ["Allow once", "Allow always", "Decline"] {
                assert_eq!(
                    paused.contains(key),
                    trigger == "refresh" && original.contains(key)
                );
            }
        }
    }
}

#[test]
fn temporary_fences_preserve_question_draft_and_scroll_position() {
    let fixture = fixture_for(
        serde_json::from_value(
            json!({"kind":"providerQuestion","requestId":"Q","prompt":"row\n".repeat(20)+"last",
            "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]}),
        )
        .unwrap(),
    );
    let frame = || text(&fixture.view(NAME, (48, 12)));
    frame();
    fixture.key(NAME, "end");
    fixture.event(
        NAME,
        json!({"type":"change","node":"answer","text":"draft"}),
    );
    let original = frame();
    assert!(original.contains("draft") && original.contains("last"));
    for refresh in [true, false] {
        let set = |paused: bool| {
            let mut screen = fixture.screen.lock().unwrap();
            let session = screen.active.as_mut().unwrap();
            if refresh {
                let slot = session.approvals.as_mut().unwrap();
                if paused {
                    slot.latest_generation += 1;
                } else if let super::ApprovalListState::Ready { generation, .. } = &mut slot.state {
                    *generation = slot.latest_generation;
                }
            } else {
                session.transcript_ready = !paused;
            }
        };
        set(true);
        assert!(frame().contains("draft"));
        fixture.event(
            NAME,
            json!({"type":"submit","node":"answer","text":"draft"}),
        );
        assert!(fixture.actions.try_recv().is_err());
        set(false);
        assert_eq!(frame(), original);
    }
}

#[test]
fn a_refresh_keeps_the_document_and_a_withdrawal_replaces_it_immediately() {
    use super::Offer;
    let initial = approval(true);
    let mut other = approval(false);
    if let Offer::ProviderApproval {
        request_id, title, ..
    } = &mut other
    {
        *request_id = "second".into();
        *title = "Replacement".into();
    }
    let fixture = fixture_for(initial.clone());
    let frame = || text(&fixture.view(NAME, (80, 24)));
    assert!(frame().contains("Read"));
    let update = |items: Option<Vec<Offer>>| {
        let mut screen = fixture.screen.lock().unwrap();
        let slot = screen.active.as_mut().unwrap().approvals.as_mut().unwrap();
        slot.latest_generation += 1;
        if let Some(items) = items {
            slot.state = ApprovalListState::Ready {
                generation: slot.latest_generation,
                items: items.into(),
            };
        }
    };
    update(None);
    assert!(frame().contains("Read") && frame().contains("Refreshing approvals"));
    {
        let mut screen = fixture.screen.lock().unwrap();
        let slot = screen.active.as_mut().unwrap().approvals.as_mut().unwrap();
        slot.state = ApprovalListState::Unavailable {
            approvals_unreadable_since_ms: None,
            generation: slot.latest_generation,
            reason: "Central away".into(),
        };
    }
    assert!(frame().contains("Approvals unavailable") && frame().contains("Read"));
    fixture.tap_and_confirm(NAME, "once");
    assert!(fixture.actions.try_recv().is_err());
    update(Some(vec![other.clone(), initial]));
    assert!(frame().contains("Read") && !frame().contains("Replacement"));
    update(Some(vec![other]));
    let next = text(&fixture.view_now(NAME, (80, 24)));
    assert!(next.contains("Replacement") && next.contains("Answered elsewhere."));
    fixture.tap_and_confirm(NAME, "once");
    assert!(fixture.actions.try_recv().is_err());
    fixture
        .now
        .fetch_add(700, std::sync::atomic::Ordering::SeqCst);
    fixture.tap_and_confirm(NAME, "once");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(crate::PluginAction::Decide{key,..}) if key.request_id=="second")
    );
}

#[test]
fn requests_names_the_last_answer_not_the_first_unanswered_generation() {
    for (state, seen) in [
        (ApprovalListState::Unknown, 0),
        (
            ApprovalListState::Unavailable {
                approvals_unreadable_since_ms: None,
                generation: 1,
                reason: "offline".into(),
            },
            1,
        ),
        (
            ApprovalListState::Ready {
                generation: 1,
                items: Default::default(),
            },
            1,
        ),
    ] {
        let fixture = fixture_for(approval(true));
        {
            let mut screen = fixture.screen.lock().unwrap();
            let slot = screen.active.as_mut().unwrap().approvals.as_mut().unwrap();
            slot.latest_generation = 1;
            slot.state = state;
        }
        fixture.command(NAME);
        let crate::PluginAction::RefreshApprovals(_, generation) =
            fixture.actions.try_recv().unwrap()
        else {
            panic!("expected list read")
        };
        assert_eq!(generation, seen);
    }
}

#[test]
fn refused_newest_uses_the_live_baseline_for_turn_controls() {
    let mut p = projection(false);
    let ticket = p.in_flight().unwrap().clone();
    p.publish(
        ticket,
        ReadPageReply::MessageTooLarge {
            target: active().target,
            needed_bytes: 555555,
            limit_bytes: 409600,
        },
    )
    .unwrap();
    let mut screen = ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    };
    let cursor = Cursor {
        epoch: 9,
        sequence: 1,
    };
    p.apply_observation(
        1,
        SessionObservation::History {
            cursor,
            record: OrderedRecord {
                sequence: 1,
                event: TranscriptEvent::TurnBaseline {
                    open_turn_id: Some("turn".into()),
                },
            },
        },
    )
    .unwrap();
    screen.apply_projection(&p);
    assert!(screen.active.as_ref().unwrap().approvals_paused());
    p.apply_observation(1, SessionObservation::SnapshotEnd(cursor))
        .unwrap();
    screen.apply_projection(&p);
    let shown = screen.active.unwrap();
    assert!(shown.newest_too_large && !shown.approvals_paused());
    assert_eq!(shown.running_turn_id.as_deref(), Some("turn"));
}
