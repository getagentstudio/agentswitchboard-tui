use super::plugin_host::Desktop;
use agentstudio_gateway_contract::observation_records::QueuePauseReason;
use agstui_switchboard_plugin::{
    ActiveSession, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin, with_bound_state,
};
use opencode_plugin_abi::{Node, Registered, Render, RequestId, interact::Handled};
use serde_json::json;

#[test]
fn restart_bar_and_pull_back_wait_for_confirmation_and_restore_only_once() {
    let host = Desktop::default();
    host.fetches.replace(Some(vec![]));
    let id = "01900000-0000-7000-8000-000000000001";
    let session=ActiveSession{
        target:serde_json::from_value(json!({"sessionId":"ses_demo","endpoint":{"serviceId":id,"endpointId":"codex-local"}})).unwrap(),
        approvals:None,pending:vec![],commands:vec![],running_turn_id:None,newer_trimmed:false,
        queue_paused:Some(QueuePauseReason::Restart),
        waiting_prompts:vec![serde_json::from_value(json!({"entryId":id,"version":7,"order":1,"state":"paused","preview":"draft\u{1b}]52;c;hidden\u{7}"})).unwrap()],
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
            format!("/api/session/ses_demo/inbox/{id}:7")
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
