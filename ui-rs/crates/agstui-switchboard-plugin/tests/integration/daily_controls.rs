use super::plugin_host::Desktop;
use agstui_switchboard_plugin::{
    ActiveSession, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin, with_bound_state,
};
use opencode_plugin_abi::{Registered, RequestId, Route, interact::Handled};
use serde_json::json;
fn screen(session: &str) -> ScreenSnapshot {
    let active = ActiveSession {
        target:serde_json::from_value(json!({"sessionId":session,"endpoint":{"serviceId":"00000000-0000-7000-8000-000000000001","endpointId":"codex-local"}})).unwrap(),
        approvals:None, approvals_fenced:false, pending:vec![],commands:vec![],catalog_notice:None,relay_closed:false,lost_at_ms:None, closed:false,archived:false,approvals_slow:false,router_unreachable:false,unreadable_waiting:None,waiting_prompts:vec![],queue_paused:None,
        turn_unresolved:false,        running_turn_id:Some("main-turn".into()),newer_trimmed:false,
    };
    ScreenSnapshot {
        active: Some(active),
        ..Default::default()
    }
}

#[test]
fn side_question_uses_one_normal_fork_and_preserves_text_on_refusal() {
    let mut host = Desktop::default();
    host.route = Route::Session {
        id: "ses_one".into(),
    };
    host.fetches.replace(Some(vec![]));
    host.toasts.replace(Some(vec![]));
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        || screen("ses_one"),
        move |action| tx.send(action).unwrap(),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle.clone(), || {
        (plugin().setup)(&mut registry.setup_with(&host))
    })
    .unwrap();
    assert!(
        registry
            .commands()
            .all(|(c, _)| c.name != "switchboard.fork")
    );
    let (_, run) = registry
        .commands()
        .find(|(c, _)| c.name == "switchboard.btw")
        .unwrap();
    assert_eq!(run(&host, None), Handled::Consume);
    assert!(host.fetches.borrow().as_ref().unwrap().is_empty());
    assert_eq!(run(&host, Some("why?")), Handled::Consume);
    assert_eq!(run(&host, Some("why?")), Handled::Consume);
    assert_eq!(host.fetches.borrow().as_ref().unwrap().len(), 1);
    assert_eq!(
        host.fetches.borrow().as_ref().unwrap()[0].path,
        "/api/session/ses_one/fork"
    );
    for reply in registry.replies() {
        reply(
            &host,
            RequestId(1),
            Err(r#"Error: UnexpectedStatus: 409: {"error":"Busy now"}"#.into()),
        );
    }
    let agstui_switchboard_plugin::PluginAction::OpenQuestion {
        parent,
        child,
        question,
    } = rx.try_recv().unwrap()
    else {
        panic!("lost question")
    };
    assert_eq!(child.unwrap_err(), "Busy now");
    assert_eq!(question, "why?");
    assert!(host.edits.borrow().is_empty());
    handle.state().finish_question(&parent);
    run(&host, Some("why?"));
    for reply in registry.replies() {
        reply(&host, RequestId(2), Ok(json!({"data":{"id":"child"}})));
    }
    assert!(
        matches!(rx.try_recv(),Ok(agstui_switchboard_plugin::PluginAction::OpenQuestion{parent,child,question}) if parent.session_id=="ses_one" && child.as_deref()==Ok("child") && question=="why?")
    );
    assert!(rx.try_recv().is_err());
    registry.dispose(Some(&host));
}
#[test]
fn only_confirmed_archive_refreshes_the_picker_and_close_stays_reloadable() {
    use agstui_switchboard_plugin::PluginAction;
    use opencode_plugin_abi::Action;
    let mut host = Desktop::default();
    host.route = Route::Session {
        id: "ses_one".into(),
    };
    host.fetches.replace(Some(vec![]));
    host.toasts.replace(Some(vec![]));
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        || screen("ses_one"),
        move |action| tx.send(action).unwrap(),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
    host.command(&registry, "switchboard.close");
    assert_eq!(
        host.fetches.borrow().as_ref().unwrap()[0].path,
        "/api/session/ses_one/close"
    );
    for reply in registry.replies() {
        reply(&host, RequestId(1), Ok(json!({"data":{"closed":true}})))
    }
    assert_eq!(
        host.toasts.borrow().as_ref().unwrap()[0].message,
        "Session closed (reloadable)"
    );
    for choice in ["cancel", "archive"] {
        host.command(&registry, "switchboard.archive");
        let Some(Action::Command { name, .. }) = host.select.take().map(|select| select.action)
        else {
            panic!("missing archive selection")
        };
        assert_eq!(host.fetches.borrow().as_ref().unwrap().len(), 1);
        registry.commands().find(|(c, _)| c.name == name).unwrap().1(&host, Some(choice));
        assert!(rx.try_recv().is_err());
    }
    assert_eq!(
        host.fetches.borrow().as_ref().unwrap()[1].path,
        "/api/session/ses_one/archive"
    );
    for reply in registry.replies() {
        reply(&host, RequestId(2), Ok(json!({"data":{"archived":true}})))
    }
    assert!(matches!(rx.try_recv(), Ok(PluginAction::RefreshSessions)));
    assert_eq!(
        host.toasts.borrow().as_ref().unwrap()[1].message,
        "Archived."
    );
    registry.dispose(Some(&host));
}
