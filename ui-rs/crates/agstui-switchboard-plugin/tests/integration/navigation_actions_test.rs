use super::*;
use agentstudio_gateway_contract::local_approval_wire::GatewayWaitingApproval;
use agstui_driving_core::{ApprovalListState, ApprovalSlot, LossCause};
use opencode_plugin_abi::{Action, Route, SlotInput};

fn clicked(node: &Node, label: &str) -> Option<String> {
    match node {
        Node::Box { children, .. } => children.iter().find_map(|n| clicked(n, label)),
        Node::Text {
            spans,
            on_click:
                Some(Click {
                    action: Action::Command { name, .. },
                    ..
                }),
            ..
        } if spans.iter().any(|s| s.text.contains(label)) => Some(name.clone()),
        _ => None,
    }
}

#[test]
fn slash_and_tap_invoke_each_action_at_phone_and_desktop_widths() {
    for width in [38, 120] {
        for (slash, label, command, title) in [
            ("sessions", "Sessions", "switchboard.sessions", "Sessions"),
            ("search", "Search", "switchboard.search", "Search sessions"),
            (
                "approvals",
                "Approvals unavailable",
                "switchboard.approvals",
                "Approvals",
            ),
            (
                "waiting",
                "1 waiting",
                "switchboard.waiting_prompts",
                "Waiting prompts",
            ),
            (
                "remove-attachments",
                "Remove attachments",
                "switchboard.remove_files",
                "Remove attachments",
            ),
            (
                "reconnect",
                "Connection lost",
                "switchboard.reconnect",
                "Refresh · Reconnect",
            ),
        ] {
            for tap in [false, true] {
                if tap && !matches!(slash, "waiting" | "reconnect" | "approvals") {
                    continue;
                }
                let mut host = Desktop::default();
                host.fetches.replace(Some(vec![]));
                let mut session = queued_session(None);
                let target = session.target.clone();
                session.transcript_ready = true;
                if slash == "reconnect" {
                    session.connection.lose(1, LossCause::Link);
                }
                session.approvals = (slash == "approvals").then_some(ApprovalSlot {
                    latest_generation: 1,
                    state: ApprovalListState::Ready {
                        generation: 1,
                        items: vec![GatewayWaitingApproval::NotShown {
                            request_id: "one".into(),
                        }]
                        .into(),
                    },
                    terminally_decided: Default::default(),
                });
                host.route = Route::Session {
                    id: target.session_id.clone(),
                };
                let snapshot = ScreenSnapshot {
                    active: Some(session),
                    can_remove_files: slash == "remove-attachments",
                    file_line: (slash == "remove-attachments").then(|| "1 file: a.png".into()),
                    ..Default::default()
                };
                let (tx, rx) = mpsc::channel();
                let screen = Arc::new(Mutex::new(if tap && slash != "waiting" {
                    ScreenSnapshot::default()
                } else {
                    snapshot.clone()
                }));
                let handle = PluginHandle::new(SwitchboardPluginState::new(
                    {
                        let current = screen.clone();
                        // Publish after setup so the command flags still reflect the old frame.
                        move || current.lock().unwrap().clone()
                    },
                    move |action| tx.send(action).unwrap(),
                ));
                let mut registry = Registered::new(plugin().id, None);
                with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host)))
                    .unwrap();
                for (entry, _) in registry.commands() {
                    for old in ["folder", "find", "requests", "remove-files", "latest"] {
                        assert!(
                            entry.slash.as_deref() != Some(old)
                                && !entry.aliases.iter().any(|alias| alias == old)
                        );
                    }
                    if matches!(
                        entry.name.as_str(),
                        "switchboard.jump_latest"
                            | "switchboard.check_status"
                            | "switchboard.restore_composer"
                            | "switchboard.interrupt"
                    ) {
                        assert!(!entry.palette);
                    }
                }
                let declared = registry
                    .commands()
                    .find(|(c, _)| c.name == command)
                    .unwrap()
                    .0;
                assert_eq!(declared.title, title, "{label}");
                assert!(declared.palette);
                *screen.lock().unwrap() = snapshot;
                let selected = if tap {
                    let mut input = SlotInput::default();
                    (input.width, input.height) = (width, 30);
                    let slot = "session.composer.top";
                    registry
                        .renders()
                        .filter(|(_, placement, _)| placement.path == slot)
                        .find_map(|(_, _, render)| {
                            match render(&host, &input, &Default::default()) {
                                Render::Show(node) => {
                                    assert_live(&host, &node);
                                    clicked(&node, label)
                                }
                                _ => None,
                            }
                        })
                } else {
                    registry
                        .commands()
                        .find(|(c, _)| {
                            c.slash.as_deref() == Some(slash)
                                || c.aliases.iter().any(|s| s == slash)
                        })
                        .map(|(c, _)| c.name.clone())
                };
                let expected = if tap && matches!(slash, "waiting" | "reconnect") {
                    format!("{command}.tap")
                } else {
                    command.to_owned()
                };
                assert_eq!(
                    selected.as_deref(),
                    Some(expected.as_str()),
                    "{width} {slash} tap={tap}"
                );
                assert_eq!(
                    host.command(&registry, selected.as_deref().unwrap()),
                    Handled::Consume
                );
                match slash {
                    "sessions" => assert!(matches!(rx.try_recv(), Ok(PluginAction::ShowSessions))),
                    "waiting" => assert!(host.select.borrow().is_some()),
                    "remove-attachments" => assert!(
                        matches!(rx.try_recv(),Ok(PluginAction::RemoveFiles(t)) if t==target)
                    ),
                    "reconnect" => {
                        assert!(matches!(rx.try_recv(),Ok(PluginAction::Reconnect(t)) if t==target))
                    }
                    _ => assert_eq!(host.opened.borrow().as_deref(), Some(command)),
                }
                assert!(rx.try_recv().is_err());
                registry.dispose(Some(&host));
            }
        }
    }
}

fn assert_live(host: &Desktop, node: &Node) {
    match node {
        Node::Box { children, .. } => {
            for child in children {
                assert_live(host, child);
            }
        }
        Node::Text {
            on_click:
                Some(Click {
                    action: Action::Command { name, .. },
                    ..
                }),
            ..
        } => assert!(!host.can_disable(name), "gated click {name}"),
        _ => {}
    }
}

#[test]
fn painted_actions_never_target_disableable_commands_before_wake() {
    use agstui_driving_core::{CommandKind, CommandLifecycle, TrackedCommand};
    for width in [38, 120] {
        for label in ["Connection lost", "1 waiting"] {
            let mut chat = queued_session(Some(QueuePauseReason::Restart));
            chat.transcript_ready = true;
            chat.newer_trimmed = true;
            chat.running_turn_id = Some("open".into());
            if label == "Connection lost" {
                chat.connection.lose(1, LossCause::Link);
            }
            if label != "1 waiting" {
                chat.commands.push(TrackedCommand {
                    target: chat.target.clone(),
                    kind: CommandKind::Prompt,
                    command_id: "prompt".into(),
                    turn_id: None,
                    lifecycle: CommandLifecycle::Wire(Outcome::CannotTellYet),
                    returned_text: Some("draft".into()),
                    router_reply: None,
                    detached_reconciling: false,
                });
            }
            let mut host = Desktop::default();
            host.route = Route::Session {
                id: chat.target.session_id.clone(),
            };
            host.fetches.replace(Some(vec![]));
            host.toasts.replace(Some(vec![]));
            // Queue availability is already published. The turn changes before wake.
            let screen = Arc::new(Mutex::new(ScreenSnapshot {
                active: Some(queued_session(Some(QueuePauseReason::Restart))),
                ..Default::default()
            }));
            let current = screen.clone();
            let (tx, rx) = mpsc::channel();
            let handle = PluginHandle::new(SwitchboardPluginState::new(
                move || current.lock().unwrap().clone(),
                move |action| tx.send(action).unwrap(),
            ));
            let mut registry = Registered::new(plugin().id, None);
            with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
            screen.lock().unwrap().active = Some(chat);
            let mut input = SlotInput::default();
            (input.width, input.height) = (width, 30);
            let mut target = None;
            for (_, _, paint) in registry.renders() {
                if let Render::Show(node) = paint(&host, &input, &Default::default()) {
                    assert_live(&host, &node);
                    target = target.or_else(|| clicked(&node, label));
                }
            }
            let name = target.unwrap_or_else(|| panic!("missing {label} at {width}"));
            if let Some(base) = name.strip_suffix(".tap") {
                let declared = registry.commands().find(|(c, _)| c.name == base).unwrap().0;
                assert!(declared.palette);
                if label == "1 waiting" {
                    assert_eq!(declared.title, "Waiting prompts");
                } else {
                    assert!(
                        declared.title.contains("Reconnect"),
                        "{label} not in {}",
                        declared.title
                    );
                }
                opencode_plugin_abi::Host::set_enabled(&host, base, false);
            }
            assert_eq!(host.command(&registry, &name), Handled::Consume);
            assert!(host.toasts.borrow().as_ref().unwrap().is_empty());
            match label {
                "Connection lost" => {
                    assert!(matches!(rx.try_recv(), Ok(PluginAction::Reconnect(_))))
                }
                _ => assert!(
                    host.select.borrow().is_some()
                        || !host.fetches.borrow().as_ref().unwrap().is_empty(),
                    "{label}"
                ),
            }
            screen.lock().unwrap().active = None;
            assert_eq!(host.command(&registry, &name), Handled::Consume);
            assert_eq!(host.toasts.borrow().as_ref().unwrap().len(), 1);
            registry.dispose(Some(&host));
        }
    }
}
