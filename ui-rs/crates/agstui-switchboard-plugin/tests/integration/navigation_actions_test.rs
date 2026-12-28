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
        for (slash, label, command) in [
            ("sessions", "Chats", "switchboard.sessions"),
            ("search", "Search", "switchboard.search"),
            ("find", "Search", "switchboard.search"),
            ("requests", "Review requests", "switchboard.approvals"),
            ("waiting", "1 waiting", "switchboard.waiting_prompts"),
            ("folder", "Choose a folder", "switchboard.folder"),
            ("remove-files", "Remove files", "switchboard.remove_files"),
            ("reconnect", "Reconnect", "switchboard.reconnect"),
            ("latest", "Reload live tail", "switchboard.jump_latest"),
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
                let handle = PluginHandle::new(SwitchboardPluginState::new(
                    move || snapshot.clone(),
                    move |action| tx.send(action).unwrap(),
                ));
                let mut registry = Registered::new(plugin().id, None);
                with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host)))
                    .unwrap();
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
                                Render::Show(node) => clicked(&node, label),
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
                assert_eq!(
                    selected.as_deref(),
                    Some(command),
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
