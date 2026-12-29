use super::plugin_host::Desktop;
use agentstudio_gateway_contract::{
    observation_records::QueuePauseReason,
    session_command_wire::{
        SessionCommandOutcome as Outcome, SessionCommandResult, UnknownCommandCause,
    },
    session_contract::SessionRef,
    session_focus_wire::SessionFocusResult,
};
use agstui_driving_core::{
    CommandReplyOrigin as Origin, DriveEffect, DriveEvent, DrivingCore, ValidatedCommandRequest,
};
use agstui_switchboard_plugin::{
    ActiveSession, PluginAction, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin,
    with_bound_state,
};
use opencode_plugin_abi::{
    Click, Node, Registered, Render, RequestId, Toast, Variant, interact::Handled, types::V2Event,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, mpsc};

const ENTRY_ID: &str = "01900000-0000-7000-8000-000000000001";

fn queued_session(paused: Option<QueuePauseReason>) -> ActiveSession {
    let state = if paused.is_some() { "paused" } else { "queued" };
    ActiveSession {
        target: serde_json::from_value(json!({
            "sessionId":"ses_demo", "endpoint":{"serviceId":ENTRY_ID,"endpointId":"codex-local"}
        }))
        .unwrap(),
        approvals: None,
        connection: Default::default(),
        live_revision: 0,
        transcript_ready: false,
        pending: vec![],
        commands: vec![],
        turn_unresolved: false,
        running_turn_id: None,
        newer_trimmed: false,
        newest_too_large: false,
        queue_paused: paused,
        catalog_notice: None,

        closed: false,
        archived: false,
        approvals_slow: false,

        unreadable_waiting: None,
        waiting_prompts: vec![
            serde_json::from_value(json!({
                "entryId":ENTRY_ID, "version":7, "order":1, "state":state,
                "preview":"draft\u{1b}]52;c;hidden\u{7}"
            }))
            .unwrap(),
        ],
    }
}

fn queue_screen(paused: Option<QueuePauseReason>) -> (Desktop, Registered) {
    let host = Desktop::default();
    host.fetches.replace(Some(vec![]));
    let session = queued_session(paused);
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        move || ScreenSnapshot {
            active: Some(session.clone()),
            ..Default::default()
        },
        |_| panic!("unexpected dispatch"),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
    (host, registry)
}

fn has_resume_button(node: &Node) -> bool {
    match node {
        Node::Box { children, .. } => children.iter().any(has_resume_button),
        Node::Text {
            spans,
            on_click: Some(click),
            ..
        } => {
            *click == Click::command("switchboard.queue_resume.tap")
                && spans.iter().any(|s| s.text.trim() == "Resume")
        }
        _ => false,
    }
}

#[test]
fn resume_bar_and_command_agree_for_remote_and_blocked_queues() {
    let command = "switchboard.queue_resume";
    for (paused, allowed) in [
        (None, false),
        (Some(QueuePauseReason::AuthorityUnavailable), false),
        (Some(QueuePauseReason::UserInterrupt), true),
        (Some(QueuePauseReason::Unspecified), true),
    ] {
        let (host, mut registry) = queue_screen(paused);
        let has_resume = registry.renders().any(|(_, _, render)| {
            matches!(
                render(&host, &Default::default(), &Default::default()),
                Render::Show(node) if has_resume_button(&node)
            )
        });
        assert_eq!(has_resume, allowed, "{paused:?}");
        assert_eq!(host.command_enabled(command), allowed, "{paused:?}");
        let result = host.command(&registry, command);
        let requests = host.fetches.take().unwrap();
        if allowed {
            assert_eq!(result, Handled::Consume);
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].method, "PATCH");
            assert_eq!(
                requests[0].path,
                format!("/api/session/ses_demo/inbox/{ENTRY_ID}:7")
            );
            assert_eq!(requests[0].body, Some(json!({"action":"resume"})));
        } else {
            assert_eq!(result, Handled::Pass);
            assert!(requests.is_empty());
        }
        registry.dispose(Some(&host));
    }
}

#[test]
fn restart_bar_and_pull_back_wait_for_confirmation_and_restore_only_once() {
    let (host, mut registry) = queue_screen(Some(QueuePauseReason::Restart));
    let bar = registry
        .renders()
        .filter(|(_, placement, _)| placement.path == "session.composer.top")
        .find_map(|(_, _, render)| {
            let Render::Show(Node::Box { children, .. }) =
                render(&host, &Default::default(), &Default::default())
            else {
                return None;
            };
            let text = children
                .iter()
                .filter_map(|n| {
                    if let Node::Text { spans, .. } = n {
                        Some(spans.iter().map(|s| s.text.as_str()).collect::<String>())
                    } else {
                        None
                    }
                })
                .collect::<String>();
            text.contains("waiting").then_some(text)
        })
        .unwrap();
    assert!(
        bar.matches("held: the Router was restarted").count() == 1
            && bar.contains("1 waiting · held: the Router was restarted")
            && bar.contains("draft")
            && !bar.contains("hidden"),
        "{bar}"
    );
    assert_eq!(
        host.command(&registry, "switchboard.queue_pull_back"),
        Handled::Consume
    );
    {
        let slot = host.fetches.borrow();
        let requests = slot.as_ref().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].path,
            format!("/api/session/ses_demo/inbox/{ENTRY_ID}:7")
        );
        assert_eq!(requests[0].body, Some(json!({"action":"pull_back"})));
    }
    assert!(host.edits.borrow().is_empty());
    for _ in 0..2 {
        for reply in registry.replies() {
            reply(
                &host,
                RequestId(1),
                Ok(json!({"data":{"text":"full draft"}})),
            );
        }
    }
    assert_eq!(*host.edits.borrow(), ["full draft"]);
    assert_eq!(
        host.command(&registry, "switchboard.queue_resume"),
        Handled::Consume
    );
    assert_eq!(
        host.fetches.borrow().as_ref().unwrap()[1].body,
        Some(json!({"action":"resume"}))
    );
    registry.dispose(Some(&host));
}

const PULL_ID: &str = "01900000-0000-7000-8000-000000000002";
const RESTORE: &str = "switchboard.restore_composer";

fn focus(core: &mut DrivingCore, target: SessionRef) {
    let effects = core.apply(DriveEvent::FocusSession { target });
    let [DriveEffect::FocusSession { arguments, .. }] = effects.as_slice() else {
        panic!("expected one focus request");
    };
    core.apply(DriveEvent::FocusAnswered {
        switch_number: arguments.switch_number,
        result: Ok(SessionFocusResult {
            accepted: true,
            current_switch_number: arguments.switch_number,
        }),
    });
}

// The host holds the fetch reply so the test can deliver it on either side of a wake.
struct PendingPullBack {
    host: Desktop,
    registry: Registered,
    core: Arc<Mutex<DrivingCore>>,
    owner: SessionRef,
    actions: mpsc::Receiver<PluginAction>,
}

impl PendingPullBack {
    fn submit() -> Self {
        let host = Desktop::default();
        host.fetches.replace(Some(vec![]));
        let session = queued_session(None);
        let owner = session.target.clone();
        let mut driving = DrivingCore::new();
        focus(&mut driving, owner.clone());
        let core = Arc::new(Mutex::new(driving));
        let reader = core.clone();
        let (tx, actions) = mpsc::channel();
        let handle = PluginHandle::new(SwitchboardPluginState::new(
            move || {
                let mut screen = ScreenSnapshot::from_core(&reader.lock().unwrap());
                if let Some(active) = &mut screen.active
                    && active.target == session.target
                    && active.commands.is_empty()
                {
                    active.waiting_prompts.clone_from(&session.waiting_prompts);
                }
                screen
            },
            move |action| tx.send(action).unwrap(),
        ));
        let mut registry = Registered::new(plugin().id, None);
        with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
        assert_eq!(
            host.command(&registry, "switchboard.queue_pull_back"),
            Handled::Consume
        );
        {
            let fetches = host.fetches.borrow();
            let [fetch] = fetches.as_deref().unwrap() else {
                panic!("expected one pull-back")
            };
            assert_eq!(fetch.method, "PATCH");
            assert_eq!(
                fetch.path,
                format!("/api/session/ses_demo/inbox/{ENTRY_ID}:7")
            );
            assert_eq!(fetch.body, Some(json!({"action":"pull_back"})));
        }
        let request = ValidatedCommandRequest::parse(
            json!({
                "requestId": PULL_ID, "action": {
                    "kind":"pullBackQueued","targetRequestId":ENTRY_ID,"expectedVersion":7
                }
            })
            .as_object()
            .unwrap()
            .clone(),
        )
        .unwrap();
        let effects = core.lock().unwrap().apply(DriveEvent::SubmitSessionAction {
            target: owner.clone(),
            request,
        });
        assert!(matches!(
            effects.as_slice(),
            [DriveEffect::SubmitCommand { .. }]
        ));
        Self {
            host,
            registry,
            core,
            owner,
            actions,
        }
    }

    fn confirm(&self, origin: Origin) {
        self.record(
            origin,
            Some(json!({"ending":{"kind":"queueChanged","change":{
                "kind":"pulledBack","parts":[
                    {"kind":"text","text":"full "},{"kind":"text","text":"draft\u{1b}[2J"}
                ]
            }}})),
        );
    }

    fn record(&self, origin: Origin, router_reply: Option<Value>) {
        self.core
            .lock()
            .unwrap()
            .apply(DriveEvent::CommandAnswered {
                target: self.owner.clone(),
                origin,
                result: SessionCommandResult {
                    command_id: PULL_ID.into(),
                    outcome: Outcome::OnRecord { receipt: 7 },
                    returned_text: None,
                    router_reply,
                },
            });
    }

    fn reply(&self, result: Result<Value, String>) {
        for reply in self.registry.replies() {
            reply(&self.host, RequestId(1), result.clone());
        }
    }

    fn wake(&self) {
        self.host.wake(&self.registry);
    }

    fn refresh_status_before_wake(&self) {
        let event = V2Event::Unknown(json!({"type":"switchboard.turn.changed","data":{}}));
        self.host.deliver(&self.registry, &event);
        assert!(self.host.command_enabled(RESTORE));
    }

    // Exercise the handler even if the palette still has the previous enabled state.
    fn invoke_restore(&self) -> Handled {
        let (_, run) = self
            .registry
            .commands()
            .find(|(c, _)| c.name == RESTORE)
            .unwrap();
        run(&self.host, None)
    }
}

#[test]
fn pull_back_after_focus_switch_restores_only_on_return_to_its_owner() {
    let mut pull = PendingPullBack::submit();
    let mut other = pull.owner.clone();
    other.session_id = "ses_other".into();
    {
        let mut core = pull.core.lock().unwrap();
        core.apply(DriveEvent::SessionDetached {
            target: pull.owner.clone(),
        });
        focus(&mut core, other.clone());
        assert_eq!(
            ScreenSnapshot::from_core(&core).active.unwrap().target,
            other
        );
    }
    pull.confirm(Origin::Submit);
    pull.reply(Err("Session changed".into()));
    pull.wake();
    assert!(pull.host.edits.borrow().is_empty());
    assert!(!pull.host.command_enabled("switchboard.restore_composer"));

    focus(&mut pull.core.lock().unwrap(), pull.owner.clone());
    pull.wake();
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    pull.wake();
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    pull.host.composer.replace(Some("later typing".into()));
    assert!(!pull.host.command_enabled(RESTORE));
    assert_eq!(pull.invoke_restore(), Handled::Pass);
    assert_eq!(pull.host.composer.borrow().as_deref(), Some("later typing"));
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    pull.registry.dispose(Some(&pull.host));
}

fn check_unknown_pull_back() -> PendingPullBack {
    let pull = PendingPullBack::submit();
    pull.core
        .lock()
        .unwrap()
        .apply(DriveEvent::CommandAnswered {
            target: pull.owner.clone(),
            origin: Origin::Submit,
            result: SessionCommandResult {
                command_id: PULL_ID.into(),
                outcome: Outcome::Unknown {
                    cause: UnknownCommandCause::LinkDropped,
                },
                router_reply: None,
                returned_text: None,
            },
        });
    pull.wake();
    assert!(pull.host.edits.borrow().is_empty());
    assert!(!pull.host.command_enabled("switchboard.restore_composer"));
    assert_eq!(
        pull.host
            .command(&pull.registry, "switchboard.check_status"),
        Handled::Consume
    );
    let PluginAction::CheckCommandStatus(args) = pull.actions.try_recv().unwrap() else {
        panic!("expected a status check");
    };
    assert_eq!(args.target, pull.owner);
    assert_eq!(args.command_id, PULL_ID);
    let effects = pull
        .core
        .lock()
        .unwrap()
        .apply(DriveEvent::PollUnknownCommands {
            target: args.target,
        });
    assert!(matches!(
        effects.as_slice(),
        [DriveEffect::CheckCommandStatus { .. }]
    ));
    pull
}

#[test]
fn unknown_pull_back_restores_once_after_check_status_confirms_it() {
    let mut pull = check_unknown_pull_back();
    pull.confirm(Origin::StatusCheck);
    pull.wake();
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    pull.wake();
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    assert_eq!(pull.host.fetches.borrow().as_ref().unwrap().len(), 1);
    assert!(pull.actions.try_recv().is_err());
    pull.registry.dispose(Some(&pull.host));
}

#[test]
fn pull_back_fetch_and_wake_share_one_insertion_in_either_order() {
    for wake_first in [true, false] {
        let mut pull = PendingPullBack::submit();
        pull.confirm(Origin::Submit);
        if wake_first {
            pull.wake();
            assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
            assert!(!pull.host.command_enabled(RESTORE));
        } else {
            pull.refresh_status_before_wake();
        }
        pull.reply(Ok(
            json!({"data":{"command_id":PULL_ID, "text":"full draft"}}),
        ));
        assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
        assert!(!pull.host.command_enabled(RESTORE));
        pull.wake();
        assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
        assert!(!pull.host.command_enabled(RESTORE));
        pull.registry.dispose(Some(&pull.host));
    }
}

#[test]
fn manual_restore_before_wake_claims_and_inserts_the_pull_back_once() {
    let mut pull = PendingPullBack::submit();
    pull.confirm(Origin::Submit);
    pull.refresh_status_before_wake();
    assert_eq!(pull.host.command(&pull.registry, RESTORE), Handled::Consume);
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    assert_eq!(pull.host.composer.borrow().as_deref(), Some("full draft"));
    assert!(!pull.host.command_enabled(RESTORE));
    assert_eq!(pull.invoke_restore(), Handled::Pass);
    pull.wake();
    pull.reply(Ok(
        json!({"data":{"command_id":PULL_ID,"text":"full draft"}}),
    ));
    assert_eq!(*pull.host.edits.borrow(), ["full draft"]);
    pull.registry.dispose(Some(&pull.host));
}

#[test]
fn pull_back_status_without_text_notifies_once_unless_refused() {
    for (reply, notify) in [
        (
            Some(json!({"kind":"answered","outcome":{
                "kind":"onRecord","eventNumber":12,"standing":"ended"
            }})),
            true,
        ),
        (
            Some(json!({"kind":"answered","ending":{
                "kind":"queueChanged","eventNumber":12,"change":{"kind":"pulledBack"}
            }})),
            true,
        ),
        (
            Some(json!({"kind":"answered","outcome":{
                "kind":"onRecord","eventNumber":12,"standing":"refused","refusal":"versionMismatch"
            }})),
            false,
        ),
        (None, false),
        (Some(json!({"ending":{"kind":"refused"}})), false),
        (Some(json!({"ending":{"kind":"beingDelivered"}})), false),
        (Some(json!({"ending":{"kind":"alreadyPlaced"}})), false),
    ] {
        let mut pull = check_unknown_pull_back();
        pull.host.toasts.replace(Some(vec![]));
        pull.record(Origin::StatusCheck, reply);
        let expected = if notify {
            vec![Toast::new(Variant::Info, "Pulled back; text unavailable")]
        } else {
            vec![]
        };
        for _ in 0..2 {
            pull.wake();
            assert_eq!(pull.host.toasts.borrow().as_ref().unwrap(), &expected);
            assert!(pull.host.edits.borrow().is_empty());
            assert!(pull.host.composer.borrow().is_none());
            assert!(!pull.host.command_enabled(RESTORE));
        }
        pull.registry.dispose(Some(&pull.host));
    }
}

#[test]
fn queue_controls_cannot_appear_before_their_commands_are_enabled() {
    let host = Desktop::default();
    let screen = Arc::new(Mutex::new(ScreenSnapshot::default()));
    let current = screen.clone();
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        move || current.lock().unwrap().clone(),
        |_| panic!("unexpected dispatch"),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
    screen.lock().unwrap().active = Some(queued_session(Some(QueuePauseReason::Restart)));
    // An unrelated redraw may run after the transport publishes its snapshot
    // and before the queued plugin wake reaches the UI thread.
    let visible = |registry: &mut Registered| {
        registry.renders().any(|(_, _, render)| {
            matches!(
                render(&host,&Default::default(),&Default::default()),
                Render::Show(node) if has_resume_button(&node)
            )
        })
    };
    let pull = "switchboard.queue_pull_back";
    assert_eq!(
        visible(&mut registry),
        host.command_enabled(pull),
        "before wake"
    );
    host.wake(&registry);
    assert!(
        visible(&mut registry) && host.command_enabled(pull),
        "after wake"
    );
}

#[path = "navigation_actions_test.rs"]
mod navigation_actions;
#[path = "queue_recovery_test.rs"]
mod queue_recovery;
