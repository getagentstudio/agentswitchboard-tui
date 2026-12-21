use super::plugin_host::Desktop;
use agentstudio_gateway_contract::observation_records::QueuePauseReason;
use agstui_switchboard_plugin::{
    ActiveSession, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin, with_bound_state,
};
use opencode_plugin_abi::{Click, Node, Registered, Render, RequestId, interact::Handled};
use serde_json::json;

const ENTRY_ID: &str = "01900000-0000-7000-8000-000000000001";

fn queue_screen(paused: Option<QueuePauseReason>) -> (Desktop, Registered) {
    let host = Desktop::default();
    host.fetches.replace(Some(vec![]));
    let state = if paused.is_some() { "paused" } else { "queued" };
    let session = ActiveSession {
        target: serde_json::from_value(json!({
            "sessionId":"ses_demo", "endpoint":{"serviceId":ENTRY_ID,"endpointId":"codex-local"}
        }))
        .unwrap(),
        approvals: None,
        pending: vec![],
        commands: vec![],
        running_turn_id: None,
        newer_trimmed: false,
        queue_paused: paused,
        waiting_prompts: vec![
            serde_json::from_value(json!({
                "entryId":ENTRY_ID, "version":7, "order":1, "state":state,
                "preview":"draft\u{1b}]52;c;hidden\u{7}"
            }))
            .unwrap(),
        ],
    };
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
            *click == Click::command("switchboard.queue_resume")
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
        .find_map(|(_, _, render)| {
            let Render::Show(Node::Box { children, .. }) =
                render(&host, &Default::default(), &Default::default())
            else {
                return None;
            };
            Some(
                children
                    .iter()
                    .filter_map(|n| {
                        if let Node::Text { spans, .. } = n {
                            Some(spans.iter().map(|s| s.text.as_str()).collect::<String>())
                        } else {
                            None
                        }
                    })
                    .collect::<String>(),
            )
        })
        .unwrap();
    assert!(
        bar.contains("Paused (Restart)") && bar.contains("draft") && !bar.contains("hidden"),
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
