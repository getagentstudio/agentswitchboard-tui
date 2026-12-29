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
            ("sessions", "Chats", "switchboard.sessions", "Chats"),
            ("search", "Search", "switchboard.search", "Search sessions"),
            ("find", "Search", "switchboard.search", "Search sessions"),
            (
                "requests",
                "Review requests",
                "switchboard.approvals",
                "Review requests",
            ),
            (
                "waiting",
                "1 waiting",
                "switchboard.waiting_prompts",
                "Waiting prompts",
            ),
            (
                "folder",
                "Choose a folder",
                "switchboard.folder",
                "Choose a folder",
            ),
            (
                "remove-files",
                "Remove files",
                "switchboard.remove_files",
                "Remove files",
            ),
            (
                "reconnect",
                "Reconnect",
                "switchboard.reconnect",
                "Refresh · Reconnect",
            ),
            (
                "latest",
                "Reload live tail",
                "switchboard.jump_latest",
                "Reload live tail",
            ),
        ] {
            for tap in [false, true] {
                let mut host = Desktop::default();
                host.fetches.replace(Some(vec![]));
                let mut session = queued_session(None);
                let target = session.target.clone();
                session.transcript_ready = true;
                session.newer_trimmed = slash == "latest";
                if slash == "reconnect" {
                    session.connection.lose(1, LossCause::Link);
                }
                session.approvals = Some(ApprovalSlot {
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
                let home = slash == "folder";
                if !home {
                    host.route = Route::Session {
                        id: target.session_id.clone(),
                    };
                }
                let snapshot = ScreenSnapshot {
                    active: (!home).then_some(session),
                    start_location: home.then(|| "Choose a folder".into()),
                    can_remove_files: slash == "remove-files",
                    file_line: (slash == "remove-files").then(|| "1 file: a.png".into()),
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
                    let slot = if home {
                        "home.footer"
                    } else {
                        "session.composer.top"
                    };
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
                let expected = if tap && matches!(slash, "waiting" | "latest" | "reconnect") {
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
                    "folder" => assert_eq!(
                        host.fetches.borrow().as_ref().unwrap()[0].path,
                        "/api/switchboard/folder"
                    ),
                    "waiting" => assert!(host.select.borrow().is_some()),
                    "remove-files" => assert!(
                        matches!(rx.try_recv(),Ok(PluginAction::RemoveFiles(t)) if t==target)
                    ),
                    "latest" => assert!(
                        matches!(rx.try_recv(),Ok(PluginAction::JumpLatest(t)) if t==target)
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
        for label in [
            "Interrupt turn",
            "Refresh",
            "Reconnect",
            "Check status",
            "Restore composer",
            "Reload live tail",
            "Send now",
            "Delete",
            "Take back",
            "Resume",
            "1 waiting",
        ] {
            let mut chat = queued_session(Some(QueuePauseReason::Restart));
            chat.transcript_ready = true;
            chat.newer_trimmed = true;
            chat.running_turn_id = Some("open".into());
            chat.newest_too_large = label == "Refresh";
            if label == "Reconnect" {
                chat.connection.lose(1, LossCause::Link);
            }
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
                        declared.title.contains(label),
                        "{label} not in {}",
                        declared.title
                    );
                }
                opencode_plugin_abi::Host::set_enabled(&host, base, false);
            }
            assert_eq!(host.command(&registry, &name), Handled::Consume);
            assert!(host.toasts.borrow().as_ref().unwrap().is_empty());
            match label {
                "Interrupt turn" => {
                    assert!(matches!(rx.try_recv(), Ok(PluginAction::Interrupt { .. })))
                }
                "Check status" => assert!(matches!(
                    rx.try_recv(),
                    Ok(PluginAction::CheckCommandStatus(_))
                )),
                "Refresh" | "Reload live tail" => {
                    assert!(matches!(rx.try_recv(), Ok(PluginAction::JumpLatest(_))))
                }
                "Reconnect" => assert!(matches!(rx.try_recv(), Ok(PluginAction::Reconnect(_)))),
                "Restore composer" => assert_eq!(host.composer.borrow().as_deref(), Some("draft")),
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
