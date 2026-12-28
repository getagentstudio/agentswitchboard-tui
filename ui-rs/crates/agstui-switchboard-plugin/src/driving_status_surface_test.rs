use super::{CHECK, LATEST, RECONNECT, RESTORE, STOP, command_status::label, recoverable};
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, active},
};
use agentstudio_gateway_contract::session_command_wire::{
    CommandNotTakenReason, CommandRefusalCause, SessionCommandOutcome as Outcome,
    UnknownCommandCause,
};
use agstui_driving_core::{CommandKind, CommandLifecycle as Life, TrackedCommand};
use opencode_plugin_abi::{Registered, interact::Handled, types::V2Event};
use serde_json::json;

fn command(lifecycle: Life) -> TrackedCommand {
    TrackedCommand {
        target: active().target,
        kind: CommandKind::Prompt,
        command_id: "cmd".into(),
        turn_id: None,
        lifecycle,
        returned_text: Some(" exact\ntext ".into()),
        router_reply: None,
        detached_reconciling: false,
    }
}

#[test]
fn side_chat_commands_never_replace_or_inflate_the_main_turn_status() {
    use agstui_driving_core::{DriveEvent, DrivingCore, ValidatedCommandRequest};

    let mut session = active();
    session.running_turn_id = Some("main".into());
    session
        .commands
        .push(command(Life::Wire(Outcome::OnRecord { receipt: 1 })));
    let mut core = DrivingCore::new();
    for (id, action) in [
        ("ask", json!({"kind":"sideChat","question":"why?"})),
        ("close", json!({"kind":"closeSideChat","sideChatId":"chat"})),
    ] {
        let wire = json!({"requestId":id,"action":action});
        core.apply(DriveEvent::SubmitSessionAction {
            target: session.target.clone(),
            request: ValidatedCommandRequest::parse(serde_json::from_value(wire).unwrap()).unwrap(),
        });
        session.commands.push(core.commands()[id].clone());
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(session.clone()),
            ..Default::default()
        });
        assert_eq!(
            crate::fixture::text(&fixture.view("switchboard.status", (76, 30))),
            "Running"
        );
    }
    session.commands.remove(0);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    assert_eq!(
        crate::fixture::text(&fixture.view("switchboard.status", (48, 24))),
        "Running"
    );
}

#[test]
fn status_shows_running_state_while_the_notice_owns_the_reason() {
    for reason in [
        "forkUnsupported",
        "turnRunning",
        "\x1b[31m   ",
        "abcdefghijklmnopqrstuvwxyz",
    ] {
        let expected = "Running";
        let mut last = command(Life::Wire(Outcome::OnRecord { receipt: 3 }));
        last.router_reply = Some(json!({"ending":{"kind":"refused","reason":reason}}));
        let mut session = active();
        session.running_turn_id = Some("turn".into());
        session.commands.push(last);
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(session),
            ..Default::default()
        });
        let view = fixture.view("switchboard.status", (48, 24));
        assert_eq!(crate::fixture::text(&view), expected);
    }
}

#[test]
fn every_lifecycle_has_a_label_and_only_unknown_results_can_poll() {
    for (life, wide, narrow, poll) in [
        (Life::Submitting, "Sending…", "Sending", false),
        (
            Life::UncertainTransport {
                cause: "lost".into(),
            },
            "Connection uncertain",
            "Uncertain",
            true,
        ),
        (Life::Wire(Outcome::Waiting), "Queued", "Queued", false),
        (Life::Wire(Outcome::InFlight), "Running", "Running", false),
        (Life::Wire(Outcome::Staging), "Preparing…", "Prep", false),
        (
            Life::Wire(Outcome::CheckingStatus),
            "Checking status…",
            "Checking",
            false,
        ),
        (
            Life::Wire(Outcome::Unknown {
                cause: UnknownCommandCause::LinkDropped,
            }),
            "Status unknown",
            "Unknown",
            true,
        ),
        (
            Life::Wire(Outcome::CannotTellYet),
            "Not known yet",
            "Not known yet",
            true,
        ),
        (Life::Wire(Outcome::Unreachable), "Offline", "Offline", true),
        (
            Life::Wire(Outcome::UnknownCommand),
            "Not known yet: look at the chat before you send it again",
            "Not known yet",
            true,
        ),
        (
            Life::Wire(Outcome::NotTaken {
                reason: CommandNotTakenReason::BadRequest,
            }),
            "Not sent",
            "Not sent",
            false,
        ),
        (
            Life::Wire(Outcome::OnRecord { receipt: 9 }),
            "Ready",
            "Ready",
            false,
        ),
        (
            Life::Wire(Outcome::NotAdmitted),
            "Session not admitted",
            "Not admitted",
            false,
        ),
        (
            Life::Wire(Outcome::Refused {
                reason: CommandRefusalCause::BadRequest,
            }),
            "Refused: invalid request",
            "Refused",
            false,
        ),
        (
            Life::Wire(Outcome::Cancelled),
            "Cancelled",
            "Cancelled",
            false,
        ),
        (Life::Wire(Outcome::Read), "Read", "Read", false),
    ] {
        assert_eq!(label(&life, false), wide);
        assert_eq!(label(&life, true), narrow);
        let mut session = active();
        let notified = matches!(life, Life::Wire(Outcome::Refused { .. }));
        session.commands.push(command(life));
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(session),
            ..Default::default()
        });
        for grid in crate::fixture::GRIDS {
            let view = fixture.view("switchboard.status", grid);
            assert_eq!(
                crate::fixture::text(&view),
                if notified {
                    ""
                } else if grid.0 <= 48 {
                    narrow
                } else {
                    wide
                }
            );
        }
        fixture.command(CHECK);
        assert_eq!(
            matches!(fixture.actions.try_recv(),Ok(PluginAction::CheckCommandStatus(args)) if args.command_id=="cmd"),
            poll
        );
    }
}

#[test]
fn restored_draft_and_interrupt_are_bound_to_the_actual_outcome_and_turn() {
    let mut session = active();
    let mut prompt = command(Life::Wire(Outcome::OnRecord { receipt: 4 }));
    let claimed = Default::default();
    assert!(recoverable(&prompt, &claimed).is_none());
    prompt.router_reply = Some(json!({"ending":{"kind":"refused"}}));
    assert_eq!(recoverable(&prompt, &claimed), Some(" exact\ntext "));
    session.commands.push(prompt);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    assert_eq!(fixture.command(RESTORE), Handled::Consume);
    assert_eq!(fixture.command(STOP), Handled::Pass);
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .running_turn_id = Some("turn-A".into());
    assert_eq!(fixture.command(STOP), Handled::Consume);
    let stop = "switchboard.confirm_stop";
    fixture.view(stop, (48, 12));
    fixture.key(stop, "enter");
    assert!(crate::fixture::text(&fixture.view(stop, (48, 12))).contains("Choose first"));
    fixture.key(stop, "right");
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(stop, "enter");
    assert_eq!(fixture.command(STOP), Handled::Pass);
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::Interrupt{turn_id,..}) if turn_id=="turn-A")
    );
    assert!(fixture.actions.try_recv().is_err());
    assert_eq!(fixture.command(LATEST), Handled::Pass);
}

#[test]
fn late_end_events_cannot_override_the_current_connection() {
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(active()),
        ..Default::default()
    });
    for kind in ["switchboard.events.lagged", "switchboard.observation.ended"] {
        assert_eq!(fixture.command(RECONNECT), Handled::Pass);
        let event = V2Event::Unknown(json!({"type":kind,"data":{}}));
        let (_, handler) = fixture
            .registry
            .events()
            .find(|(types, _)| types.iter().any(|s| s == kind))
            .unwrap();
        handler(Registered::new("host", None).setup().host(), &event);
        assert_eq!(fixture.command(RECONNECT), Handled::Pass);
        assert!(fixture.actions.try_recv().is_err());
    }
}

#[test]
fn trimmed_window_offers_live_tail_reload() {
    use opencode_plugin_abi::{Node, Render};
    let mut session = active();
    session.newer_trimmed = true;
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    let (_, _, render) = fixture.registry.renders().next().unwrap();
    let mut host = Registered::new("host", None);
    let Render::Show(Node::Box { children, .. }) = render(
        host.setup().host(),
        &Default::default(),
        &Default::default(),
    ) else {
        panic!("missing reload action")
    };
    assert!(children.iter().any(|node| matches!(node, Node::Text {spans, ..} if spans.iter().any(|span| span.text == "Reload live tail · End"))));
    assert_eq!(fixture.command(LATEST), Handled::Consume);
    assert!(
        matches!(fixture.actions.try_recv(), Ok(PluginAction::JumpLatest(target)) if target == active().target)
    );
}

use opencode_plugin_abi::{
    Action, Attention, ComposerEdit, Dialog, Fetch, Host, Read, RequestId, Rgba, Route, ThemeMode,
    Toast,
};
#[derive(Default)]
struct RestoreHost(std::cell::RefCell<Option<ComposerEdit>>);

impl Read for RestoreHost {
    fn composer(&self) -> Option<opencode_plugin_abi::Composer> {
        let text = match self.0.borrow().as_ref() {
            Some(ComposerEdit::Set { text }) => text.clone(),
            _ => String::new(),
        };
        Some(serde_json::from_value(json!({"text":text,"cursor":0,"focused":true})).unwrap())
    }
    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::Dark
    }
    fn color(&self, _: &str) -> Option<Rgba> {
        None
    }
}

impl Host for RestoreHost {
    fn edit_composer(&self, edit: ComposerEdit) {
        self.0.replace(Some(edit));
    }
    fn storage_set(&self, _: &str, _: serde_json::Value) {
        panic!("unexpected storage")
    }
    fn dispatch(&self, _: &str, _: Option<&str>) {
        panic!("unexpected command")
    }
    fn toast(&self, _: Toast) {
        panic!("unexpected toast")
    }
    fn attention(&self, _: Attention) {
        panic!("unexpected attention")
    }
    fn open_route(&self, _: &str) {
        panic!("unexpected route")
    }
    fn navigate(&self, _: Route) {
        panic!("unexpected navigation")
    }
    fn try_fetch(&self, _: Fetch) -> Result<RequestId, String> {
        Err("unexpected fetch".into())
    }
    fn dialog(&self, _: Dialog) {
        panic!("unexpected dialog")
    }
    fn copy(&self, _: &str, _: Option<Action>) {
        panic!("unexpected copy")
    }
}

#[test]
fn prompt_restore_sets_only_terminal_safe_text() {
    let mut session = active();
    let mut prompt = command(Life::Wire(Outcome::OnRecord { receipt: 4 }));
    prompt.router_reply = Some(json!({"ending":{"kind":"refused"}}));
    prompt.returned_text = Some("safe\x1b[31m\x1b]osc\nline2\u{200b}\u{e0041}".into());
    session.commands.push(prompt);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    let host = RestoreHost::default();
    assert_eq!(
        super::activate(&host, fixture.handle.state(), RESTORE),
        Handled::Consume
    );
    assert!(matches!(host.0.take(),Some(ComposerEdit::Set{text}) if text=="safe\nline2"));
}

#[test]
fn recorded_state_distinguishes_refusal_queue_running_and_only_counts_pending() {
    for (ending, running, expected) in [
        (json!({"kind":"refused","reason":"busy"}), true, "Running"),
        (json!({"kind":"queued"}), true, "Running"),
        (json!({"kind":"queued"}), false, "Queued"),
        (json!({"kind":"started"}), false, "Ready"),
    ] {
        let mut session = active();
        session.running_turn_id = running.then(|| "turn".into());
        let mut last = command(Life::Wire(Outcome::OnRecord { receipt: 3 }));
        last.router_reply = Some(json!({"ending":ending}));
        session.commands = vec![command(Life::Wire(Outcome::Read)), last];
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(session),
            ..Default::default()
        });
        assert_eq!(
            crate::fixture::text(&fixture.view("switchboard.status", (76, 30))),
            expected
        );
    }
    let mut session = active();
    session.commands = vec![
        command(Life::Wire(Outcome::Cancelled)),
        command(Life::Submitting),
        command(Life::Wire(Outcome::Waiting)),
    ];
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    assert_eq!(
        crate::fixture::text(&fixture.view("switchboard.status", (76, 30))),
        "Queued · 2 pending"
    );
}

#[test]
fn an_ended_observation_cannot_offer_to_reconnect_a_dead_relay() {
    let mut session = active();
    session
        .connection
        .lose(0, agstui_driving_core::LossCause::Relay);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    assert_eq!(fixture.command(RECONNECT), Handled::Pass);
    assert!(fixture.actions.try_recv().is_err());
}

#[test]
fn waiting_bar_owns_the_queued_label() {
    let mut session = active();
    session.unreadable_waiting = std::num::NonZeroU32::new(1);
    let mut last = command(Life::Wire(Outcome::OnRecord { receipt: 1 }));
    last.router_reply = Some(json!({"ending":{"kind":"queued"}}));
    session.commands.push(last);
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    assert_eq!(
        crate::fixture::text(&fixture.view("switchboard.status", (48, 24))),
        ""
    );
}

#[test]
fn unreadable_list_warns_in_the_f7_slot_until_recovery_unless_disconnected() {
    use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval;
    use agstui_driving_core::{ApprovalListState, ApprovalSlot};
    use opencode_plugin_abi::{Node, Render};

    let mut session = active();
    session.approvals = Some(ApprovalSlot {
        latest_generation: 1,
        state: ApprovalListState::Unknown,
        terminally_decided: Default::default(),
    });
    let fixture = Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    });
    let (_, _, render) = fixture.registry.renders().next().unwrap();
    let labels = || {
        let mut host = Registered::new("host", None);
        match render(
            host.setup().host(),
            &Default::default(),
            &Default::default(),
        ) {
            Render::Hide => Vec::new(),
            Render::Show(Node::Box { children, .. }) => children
                .into_iter()
                .filter_map(|row| match row {
                    Node::Text { spans, .. } => Some(spans[0].text.clone()),
                    _ => None,
                })
                .collect(),
            _ => panic!("unexpected slot"),
        }
    };
    let update = |state, fenced: bool| {
        let mut screen = fixture.screen.lock().unwrap();
        let session = screen.active.as_mut().unwrap();
        session.transcript_ready = !fenced;
        session.approvals.as_mut().unwrap().state = state;
    };
    let failed = |reason: &str| ApprovalListState::Unavailable {
        generation: 1,
        reason: reason.into(),
    };
    assert!(labels().is_empty());
    update(failed("this gateway reads no approvals"), false);
    assert!(labels().is_empty());
    update(failed("Central's reply could not be read"), false);
    assert_eq!(labels(), ["F7 Requests not readable"]);
    let loss = |at: Option<u64>| {
        fixture
            .screen
            .lock()
            .unwrap()
            .active
            .as_mut()
            .unwrap()
            .connection = at.map_or(agstui_driving_core::ChatConnection::Live, |since| {
            agstui_driving_core::ChatConnection::Lost {
                since,
                cause: agstui_driving_core::LossCause::Link,
            }
        })
    };
    loss(Some(0));
    let disconnected = labels();
    assert!(disconnected[0].starts_with("Connection lost"));
    assert!(
        !disconnected
            .iter()
            .any(|label| label.contains("not readable"))
    );
    loss(None);
    update(failed("Too many requests"), true);
    assert!(labels().is_empty());
    update(failed("timeout"), false);
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .connection
        .returning(0);
    assert_eq!(labels(), [crate::connection_notice::RETURNING]);
    loss(None);
    assert_eq!(labels(), ["F7 Requests not readable"]);
    update(
        ApprovalListState::Ready {
            generation: 1,
            items: vec![GatewayWaitingApproval::NotShown {
                request_id: "x".into(),
            }]
            .into(),
        },
        false,
    );
    assert_eq!(labels(), ["F7 Review requests"]);
    let generation = |next| {
        fixture
            .screen
            .lock()
            .unwrap()
            .active
            .as_mut()
            .unwrap()
            .approvals
            .as_mut()
            .unwrap()
            .latest_generation = next
    };
    generation(2);
    assert_eq!(
        labels(),
        ["F7 Review requests"],
        "a refresh must not hide the waiting request"
    );
    generation(1);
    loss(Some(0));
    let rows = labels();
    assert!(rows[0].starts_with("Connection lost"));
    assert!(!rows.iter().any(|l| l.contains("F7")));
    loss(None);
    update(
        ApprovalListState::Ready {
            generation: 1,
            items: Default::default(),
        },
        false,
    );
    assert!(labels().is_empty());
}

#[test]
fn lost_link_hides_ready_and_running_until_observed_again() {
    for turn in [None, Some("active".to_owned())] {
        let mut session = active();
        session
            .connection
            .lose(480_000, agstui_driving_core::LossCause::Link);
        session.running_turn_id = turn;
        session.commands = vec![command(Life::Wire(Outcome::OnRecord { receipt: 1 }))];
        let fixture = Fixture::new(ScreenSnapshot {
            active: Some(session),
            ..Default::default()
        });
        assert_eq!(
            crate::fixture::text(&fixture.view("switchboard.status", (80, 30))),
            ""
        );
    }
}

#[path = "chat_status_test.rs"]
mod chat_status;
