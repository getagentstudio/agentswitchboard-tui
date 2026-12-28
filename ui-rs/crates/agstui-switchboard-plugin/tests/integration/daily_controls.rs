use super::plugin_host::Desktop;
use agstui_switchboard_plugin::{
    ActiveSession, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin, with_bound_state,
};
use opencode_plugin_abi::{Registered, RequestId, Route, interact::Handled};
use serde_json::json;
fn screen(session: &str) -> ScreenSnapshot {
    let active = ActiveSession {
        target:serde_json::from_value(json!({"sessionId":session,"endpoint":{"serviceId":"00000000-0000-7000-8000-000000000001","endpointId":"codex-local"}})).unwrap(),
        approvals:None, connection:Default::default(),live_revision:0,transcript_ready:true, pending:vec![],commands:vec![],catalog_notice:None, closed:false,archived:false,approvals_slow:false,unreadable_waiting:None,waiting_prompts:vec![],queue_paused:None,
        turn_unresolved:false,        running_turn_id:Some("main-turn".into()),newer_trimmed:false,newest_too_large:false,
    };
    ScreenSnapshot {
        active: Some(active),
        ..Default::default()
    }
}

#[test]
fn stale_session_row_keeps_the_picker_and_explains_the_refusal() {
    use agentstudio_gateway_contract::session_list_wire::ListedSession;
    use agstui_driving_core::SessionListViewState;
    const PICKER: &str = "switchboard.sessions";
    let host = Desktop::default();
    host.toasts.replace(Some(vec![]));
    let generation = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));
    let current = generation.clone();
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        move || ScreenSnapshot {
            sessions: SessionListViewState::Loaded {
                generation: current.load(std::sync::atomic::Ordering::Relaxed),
                sessions: vec![ListedSession {
                    session_id: "ses_one".into(),
                    machine_id: "m".into(),
                    title: "First".into(),
                    session_state: None,
                    registered_at_ms: None,
                    machine_label: None,
                    endpoint: None,
                    workspace_id: None,
                }],
                partial: false,
                workspace_filter_applied: None,
            },
            ..Default::default()
        },
        |_| panic!("a stale row must not open a chat"),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
    host.open(&registry, "sessions", PICKER);
    let view = host.render(&registry, PICKER, (120, 36));
    assert!(super::plugin_host::view_text(&view).contains("First"));
    generation.store(2, std::sync::atomic::Ordering::Relaxed);
    host.key(&registry, PICKER, "enter");
    registry
        .commands()
        .find(|(c, _)| c.name == "switchboard.open_row")
        .unwrap()
        .1(&host, Some("1:false:0"));
    assert_eq!(host.opened.borrow().as_deref(), Some(PICKER));
    let notices = host.toasts.take().unwrap();
    assert_eq!(notices.len(), 2);
    assert!(
        notices
            .iter()
            .all(|notice| notice.message.contains("list changed"))
    );
    registry.dispose(Some(&host));
}

#[test]
fn unreadable_queue_choice_explains_why_no_request_was_sent() {
    use opencode_plugin_abi::Action;
    let mut host = Desktop::default();
    host.route = Route::Session {
        id: "ses_one".into(),
    };
    host.fetches.replace(Some(vec![]));
    host.toasts.replace(Some(vec![]));
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        || {
            let mut snapshot = screen("ses_one");
            snapshot.active.as_mut().unwrap().unreadable_waiting = std::num::NonZeroU32::new(1);
            snapshot
        },
        |_| panic!("unexpected action"),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
    host.command(&registry, "switchboard.waiting_prompts");
    let Action::Command { name, .. } = host.select.take().unwrap().action;
    registry.commands().find(|(c, _)| c.name == name).unwrap().1(&host, Some(""));
    assert!(host.fetches.borrow().as_ref().unwrap().is_empty());
    assert_eq!(
        host.toasts.borrow().as_ref().unwrap()[0].message,
        "That queued prompt couldn't be read."
    );
    registry.dispose(Some(&host));
}

#[test]
fn side_question_reserves_one_fork_until_delivery_finishes() {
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
    let agstui_switchboard_plugin::PluginAction::OpenQuestion { parent, question } =
        rx.try_recv().unwrap()
    else {
        panic!("missing question")
    };
    assert_eq!(question, "why?");
    assert!(rx.try_recv().is_err());
    assert!(host.edits.borrow().is_empty());
    handle.state().finish_question(&parent);
    run(&host, Some("next"));
    assert!(
        matches!(rx.try_recv(),Ok(agstui_switchboard_plugin::PluginAction::OpenQuestion{question,..}) if question=="next")
    );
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
