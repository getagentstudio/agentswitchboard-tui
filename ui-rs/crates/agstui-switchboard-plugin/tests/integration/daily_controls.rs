use super::plugin_host::Desktop;
use agstui_switchboard_plugin::{
    ActiveSession, PluginHandle, ScreenSnapshot, SwitchboardPluginState, plugin, with_bound_state,
};
use opencode_plugin_abi::{
    Registered, RequestId, Route,
    interact::Handled,
    v2::{Memo, MountId, Node, SurfaceInput, View},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const PANEL: &str = "switchboard.side_chat";

fn screen(session: &str) -> ScreenSnapshot {
    let active = ActiveSession {
        target:serde_json::from_value(json!({"sessionId":session,"endpoint":{"serviceId":"00000000-0000-7000-8000-000000000001","endpointId":"codex-local"}})).unwrap(),
        approvals:None, approvals_fenced:false, pending:vec![],commands:vec![],catalog_notice:None,relay_closed:false,lost_at_ms:None,unreadable_waiting:None,waiting_prompts:vec![],queue_paused:None,
        turn_unresolved:false,        running_turn_id:Some("main-turn".into()),newer_trimmed:false,
    };
    ScreenSnapshot {
        active: Some(active),
        ..Default::default()
    }
}

fn panel(host: &Desktop, registry: &Registered, width: u16, height: u16, forced: bool) -> String {
    let surface = registry
        .surfaces()
        .iter()
        .find(|s| s.name == PANEL)
        .unwrap();
    let mut input = SurfaceInput::default();
    (input.width, input.height) = (width, height);
    input.panel = Some(
        serde_json::from_value(
            json!({"width":width,"focused":true,"fullscreen":forced,"forced":forced}),
        )
        .unwrap(),
    );
    let tree = (surface.view)(&mut View::new(
        host,
        &input,
        &MountId::new(PANEL, PANEL, 1),
        &mut Memo::default(),
        &mut |_| panic!("content"),
        &mut |_| {},
    ));
    serde_json::to_string(&tree).unwrap()
}

fn assert_follow_up_spacing(rendered: &str) {
    let panel: Node = serde_json::from_str(rendered).unwrap();
    let history = panel
        .children()
        .iter()
        .find(|node| node.id() == Some("side-history"))
        .unwrap();
    let [first, Node::Markdown { .. }, gap, next, _] = history.children() else {
        panic!("expected two turns separated by one blank row: {history:?}")
    };
    assert_eq!(super::plugin_host::view_text(first), "You: first?");
    assert_eq!(super::plugin_host::view_text(gap), "");
    assert_eq!(super::plugin_host::view_text(next), "You: follow?");
}

fn side_chat_host() -> (Desktop, Registered, Arc<Mutex<ScreenSnapshot>>) {
    let mut host = Desktop::default();
    host.route = Route::Session {
        id: "ses_one".into(),
    };
    host.fetches.replace(Some(vec![]));
    host.toasts.replace(Some(vec![]));
    let session = Arc::new(Mutex::new(screen("ses_one")));
    let read = session.clone();
    let handle = PluginHandle::new(SwitchboardPluginState::new(
        move || read.lock().unwrap().clone(),
        |_| panic!("disturbed the main turn"),
    ));
    let mut registry = Registered::new(plugin().id, None);
    with_bound_state(handle, || (plugin().setup)(&mut registry.setup_with(&host))).unwrap();
    (host, registry, session)
}

fn ask(host: &Desktop, registry: &Registered, question: &str) {
    let (_, run) = registry
        .commands()
        .find(|(c, _)| c.name == "switchboard.btw")
        .unwrap();
    assert_eq!(run(host, Some(question)), Handled::Consume);
}

fn complete_request(host: &Desktop, registry: &Registered, id: u64, result: Result<Value, String>) {
    for reply in registry.replies() {
        reply(host, RequestId(id), result.clone())
    }
}

fn input_event(host: &Desktop, registry: &Registered, kind: &str, text: &str) {
    let event =
        serde_json::from_value(json!({"type":kind,"node":"side-question","text":text})).unwrap();
    let surface = registry
        .surfaces()
        .iter()
        .find(|s| s.name == PANEL)
        .unwrap();
    assert_eq!(
        surface.handler.as_ref().unwrap()(host, &event),
        Handled::Consume
    );
}

fn draft(host: &Desktop, registry: &Registered) -> String {
    let tree: Node = serde_json::from_str(&panel(host, registry, 76, 30, true)).unwrap();
    let input = tree
        .children()
        .iter()
        .find(|node| node.id() == Some("side-question"))
        .unwrap();
    super::plugin_host::view_text(input)
}

fn assert_fresh_thread_after_close(result: Result<Value, String>, reason: &str) {
    let (host, mut registry, _) = side_chat_host();
    ask(&host, &registry, "first?");
    complete_request(
        &host,
        &registry,
        1,
        Ok(json!({"data":{"sideChatId":"old","answer":"old answer"}})),
    );
    assert!(panel(&host, &registry, 76, 30, true).contains("old answer"));
    host.key(&registry, PANEL, "ctrl+n");
    complete_request(&host, &registry, 2, result);
    let reset = panel(&host, &registry, 76, 30, true);
    assert!(reset.contains(&format!("Previous side chat may still be open: {reason}")));
    assert!(!reset.contains("old answer") && !reset.contains("first?"));
    ask(&host, &registry, "fresh?");
    complete_request(
        &host,
        &registry,
        3,
        Ok(json!({"data":{"sideChatId":"new","answer":"new answer"}})),
    );
    assert!(panel(&host, &registry, 76, 30, true).contains("new answer"));
    ask(&host, &registry, "follow?");
    let calls = host.fetches.take().unwrap();
    let [_, close, fresh, follow] = calls.as_slice() else {
        panic!("expected first question, close, new question and follow-up");
    };
    assert_eq!(close.method, "DELETE");
    assert_eq!(close.path, "/api/session/ses_one/side-chat/old");
    assert_eq!(fresh.method, "POST");
    assert_eq!(fresh.path, "/api/session/ses_one/side-chat");
    assert_eq!(fresh.body, Some(json!({"question":"fresh?"})));
    assert_eq!(
        follow.body,
        Some(json!({"question":"follow?","sideChatId":"new"}))
    );
    registry.dispose(Some(&host));
}

#[test]
fn refused_side_chat_close_warns_and_starts_a_fresh_thread() {
    assert_fresh_thread_after_close(Err("SideChatUnsupported".into()), "SideChatUnsupported");
}

#[test]
fn unconfirmed_side_chat_close_warns_and_starts_a_fresh_thread() {
    for data in [json!({"closed":false}), json!({})] {
        assert_fresh_thread_after_close(Ok(json!({"data":data})), "Command outcome unknown");
    }
}

#[test]
fn pending_side_chat_command_warns_and_saves_only_into_an_empty_draft() {
    for (typed, expected) in [("", "second?"), ("my draft", "my draft")] {
        let (host, mut registry, _) = side_chat_host();
        ask(&host, &registry, "first?");
        input_event(&host, &registry, "change", typed);
        ask(&host, &registry, "second?");
        assert_eq!(host.fetches.borrow().as_ref().unwrap().len(), 1);
        assert_eq!(draft(&host, &registry), expected);
        let toasts = host.toasts.take().unwrap();
        assert_eq!(toasts.len(), 1);
        assert!(
            toasts[0]
                .message
                .contains("Wait for the current side-chat reply")
        );
        complete_request(
            &host,
            &registry,
            1,
            Ok(json!({"data":{"sideChatId":"one","answer":"answer"}})),
        );
        let saved = draft(&host, &registry);
        assert_eq!(saved, expected);
        input_event(&host, &registry, "submit", &saved);
        assert_eq!(draft(&host, &registry), "");
        assert_eq!(
            host.fetches.take().unwrap()[1].body,
            Some(json!({"question":expected,"sideChatId":"one"}))
        );
        registry.dispose(Some(&host));
    }
}

#[test]
fn command_during_side_chat_close_stays_in_the_new_thread_input() {
    let (host, mut registry, _) = side_chat_host();
    ask(&host, &registry, "first?");
    complete_request(
        &host,
        &registry,
        1,
        Ok(json!({"data":{"sideChatId":"old","answer":"answer"}})),
    );
    host.key(&registry, PANEL, "ctrl+n");
    ask(&host, &registry, "fresh?");
    complete_request(&host, &registry, 2, Ok(json!({"data":{"closed":true}})));
    assert_eq!(draft(&host, &registry), "fresh?");
    assert_eq!(host.fetches.take().unwrap().len(), 2);
    assert_eq!(host.toasts.take().unwrap().len(), 1);
    registry.dispose(Some(&host));
}

#[test]
fn ready_side_chat_command_keeps_a_different_draft_even_on_failure() {
    let (host, mut registry, _) = side_chat_host();
    host.command(&registry, "switchboard.btw");
    input_event(&host, &registry, "change", "my draft");
    ask(&host, &registry, "other?");
    assert_eq!(draft(&host, &registry), "my draft");
    assert_eq!(
        host.fetches.borrow().as_ref().unwrap()[0].body,
        Some(json!({"question":"other?"}))
    );
    complete_request(
        &host,
        &registry,
        1,
        Ok(json!({"data":{"sideChatId":"one","answer":"answer"}})),
    );
    assert_eq!(draft(&host, &registry), "my draft");
    ask(&host, &registry, "another?");
    complete_request(&host, &registry, 2, Err("refused".into()));
    assert_eq!(draft(&host, &registry), "my draft");
    input_event(&host, &registry, "change", "");
    ask(&host, &registry, "retry?");
    complete_request(&host, &registry, 3, Err("refused".into()));
    assert_eq!(draft(&host, &registry), "retry?");
    registry.dispose(Some(&host));
}

#[test]
fn side_chat_uses_the_current_parent_and_confirms_thread_reset() {
    let (mut host, mut registry, session) = side_chat_host();
    let (_, run) = registry
        .commands()
        .find(|(c, _)| c.name == "switchboard.btw")
        .unwrap();
    assert_eq!(run(&host, None), Handled::Consume);
    assert_eq!(host.opened.borrow().as_deref(), Some(PANEL));
    assert!(host.fetches.borrow().as_ref().unwrap().is_empty());
    let input = host.focus.take().unwrap();
    assert!(panel(&host, &registry, 48, 24, true).contains("[full]"));
    run(&host, Some("first?"));
    let pending = panel(&host, &registry, 120, 36, false);
    assert!(
        pending.contains("Thinking...")
            && pending.contains("first?")
            && pending.contains("[split]")
    );
    let complete = |host: &Desktop, id, result: Result<Value, String>| {
        complete_request(host, &registry, id, result);
    };
    complete(
        &host,
        1,
        Ok(json!({"data":{"sideChatId":"one","answer":"**private**"}})),
    );
    let submit = |host: &Desktop, text: &str| {
        let event =
            serde_json::from_value(json!({"type":"submit","node":input,"text":text})).unwrap();
        registry
            .surfaces()
            .iter()
            .find(|s| s.name == PANEL)
            .unwrap()
            .handler
            .as_ref()
            .unwrap()(host, &event);
    };
    submit(&host, "follow?");
    assert_follow_up_spacing(&panel(&host, &registry, 120, 36, false));
    complete(&host, 2, Err("SideChatUnsupported".into()));
    let failure = panel(&host, &registry, 76, 30, false);
    assert!(failure.contains("SideChatUnsupported") && failure.contains("follow?"));
    submit(&host, "follow?");
    *session.lock().unwrap() = screen("ses_two");
    host.route = Route::Session {
        id: "ses_two".into(),
    };
    let other = panel(&host, &registry, 76, 30, true);
    assert!(!other.contains("follow?") && !other.contains("private"));
    complete(
        &host,
        3,
        Ok(json!({"data":{"sideChatId":"one","answer":"second answer"}})),
    );
    assert!(!panel(&host, &registry, 76, 30, true).contains("second answer"));
    *session.lock().unwrap() = screen("ses_one");
    host.route = Route::Session {
        id: "ses_one".into(),
    };
    let settled = panel(&host, &registry, 76, 30, true);
    assert_follow_up_spacing(&settled);
    assert!(settled.contains("second answer") && !settled.contains("Thinking"));
    host.key(&registry, PANEL, "ctrl+y");
    assert_eq!(host.copied.take().as_deref(), Some("second answer"));
    *session.lock().unwrap() = screen("ses_two");
    host.route = Route::Session {
        id: "ses_two".into(),
    };
    assert!(!panel(&host, &registry, 48, 24, true).contains("private"));
    *session.lock().unwrap() = screen("ses_one");
    host.route = Route::Session {
        id: "ses_one".into(),
    };
    host.key(&registry, PANEL, "ctrl+n");
    complete(&host, 4, Ok(json!({"data":{"closed":true}})));
    assert!(!panel(&host, &registry, 120, 36, false).contains("private"));
    let calls = host.fetches.take().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].path, "/api/session/ses_one/side-chat");
    assert_eq!(calls[0].body, Some(json!({"question":"first?"})));
    assert_eq!(
        calls[1].body,
        Some(json!({"question":"follow?","sideChatId":"one"}))
    );
    assert_eq!(calls[3].method, "DELETE");
    assert_eq!(calls[3].path, "/api/session/ses_one/side-chat/one");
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
        "Session archived"
    );
    registry.dispose(Some(&host));
}
