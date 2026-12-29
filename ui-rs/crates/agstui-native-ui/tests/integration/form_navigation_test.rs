use super::relay_server;
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::input::{Event, KeyEvent};
use relay_server::WORKSPACE;
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};
#[test]
fn the_navigation_commands_work_while_an_inline_form_owns_input() {
    use adapter_api::generated::V2Event;
    use opencode_tui::routes::session::form::{FORM_MODE, FormPrompt};
    use opentui::widget::Container;
    use relay_server::SESSION;

    crate::shell_schedule::one_worker!();
    let (ui, relay) = UnixStream::pair().unwrap();
    // OpenCode maps the first Ctrl+C on an empty text field to form.cancel.
    // The second exits even if the relay has not yet read that cancellation.
    struct NavigationPeer;
    impl relay_server::Script for NavigationPeer {
        fn take_hold(&mut self) -> bool {
            false
        }
        fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
            if name != "approval_decide" {
                return None;
            }
            assert_eq!(args["requestId"], "q");
            assert_eq!(
                args["answer"],
                json!({"kind":"question","answer":{"kind":"declined"}})
            );
            Some(json!({"kind":"savedDecision"}))
        }
    }
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut NavigationPeer),
        )
    });
    let options = CliOptions {
        machine: None,
        session: Some(SESSION.parse().unwrap()),
        workspace: Some(WORKSPACE.parse().unwrap()),
    };
    let result = run_with_stream(
        crate::shell_schedule::default_app(),
        ui,
        options,
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            // Hold the question-first ordering until every key has been routed.
            let question: V2Event = serde_json::from_value(serde_json::json!({
                    "id":"evt_question", "created":1, "type":"form.created",
                    "location":{"directory":agstui_opencode_transport::UNREPORTED_FOLDER},
                    "data":{"form":{"id":"frm_question","sessionID":SESSION,
                        "title":"Which notebook?","fields":[{"key":"name","type":"string","title":"Name"}]}}
                })).unwrap();
            tui.data.apply([question]);
            let form = tui.data.read(|state| state.forms(SESSION, None)[0].clone());
            let prompt = FormPrompt::new(tui, form);
            tui.app.root().add(prompt.root());
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let _mounted = &prompt;
                let ui = weak.upgrade().unwrap();
                let commands = ["sessions", "sessions", "search", "approvals"];
                if phase == 8 {
                    phase += 1;
                    cx.app().defer(|cx| {
                        for _ in 0..2 {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("ctrl+c").unwrap()));
                        }
                    });
                    return;
                }
                let Some(name) = commands.get(phase / 2).copied() else {
                    return;
                };
                if phase % 2 == 1 {
                    let Some(key) = ui.dialogs.key() else { return };
                    assert_eq!(key, format!("switchboard.agstui/switchboard.{name}"));
                    cx.app().defer(move |_| ui.dialogs.clear());
                } else {
                    if !frame.text().contains("Which notebook?") || ui.dialogs.is_open() {
                        return;
                    }
                    assert_eq!(ui.keymap.mode(), FORM_MODE);
                    let step = phase;
                    cx.app().defer(move |cx| match step {
                        0 => {
                            ui.keymap.dispatch("switchboard.sessions", None);
                        }
                        2 => {
                            for key in ["ctrl+x", "l"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        }
                        _ => {
                            ui.keymap.dispatch(&format!("switchboard.{name}"), None);
                        }
                    });
                }
                phase += 1;
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |_| {
                panic!("empty inline form swallowed both exit keys")
            });
        },
    );
    assert_eq!(result, Ok(()));
    server.join().unwrap();
}

use relay_server::SESSION;
use serde_json::{Value, json};
struct QuestionPeer {
    visible: Arc<std::sync::atomic::AtomicBool>,
    outcome: &'static str,
    decisions: Vec<Value>,
    prompts: Vec<Value>,
    proxy: opentui::app::AppProxy,
}

impl relay_server::Script for QuestionPeer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        Some(match name {
            "session_approvals_list" => {
                let items = if self.visible.load(std::sync::atomic::Ordering::SeqCst)
                    && (self.decisions.is_empty() || self.outcome == "unavailable")
                {
                    json!([{"kind":"providerQuestion","requestId":"frm_question","prompt":"Which notebook?",
                    "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]}])
                } else {
                    json!([])
                };
                json!({"status":"ready","items":items})
            }
            "approval_decide" => {
                self.decisions.push(args.clone());
                if self.outcome == "savedDecision" {
                    json!({"kind":"savedDecision"})
                } else {
                    json!({"kind":self.outcome,"reason":"private detail"})
                }
            }
            "session_command_submit" => {
                self.prompts
                    .push(args["request"]["action"]["parts"][0]["text"].clone());
                assert!(
                    self.proxy
                        .send(relay_server::PromptSeen(self.prompts.len()))
                        .is_ok()
                );
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}})
            }
            _ => return None,
        })
    }
}

#[test]
fn dismiss_question_then_send_from_composer() {
    dismiss_question("savedDecision", false, None)
}
#[test]
fn dismiss_question_twice_keeps_the_draft() {
    dismiss_question("savedDecision", true, None)
}
#[test]
fn dismiss_question_save_refused() {
    dismiss_question("unavailable", false, Some("Could not save your response."))
}
#[test]
fn dismiss_question_answered_elsewhere() {
    dismiss_question("alreadyDecided", false, Some("Already answered elsewhere."))
}

fn dismiss_question(outcome: &'static str, double: bool, error: Option<&'static str>) {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let sent = relay_server::prompt_count(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let visible = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut peer = QuestionPeer {
        visible: visible.clone(),
        outcome,
        decisions: vec![],
        prompts: vec![],
        proxy: app.proxy(),
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let options = CliOptions {
        machine: None,
        session: Some(SESSION.parse().unwrap()),
        workspace: Some(WORKSPACE.parse().unwrap()),
    };
    let done = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = done.clone();
    let question_visibility_clock = Arc::new(ManualLinkClock::new());
    let result = run_with_stream(
        app,
        ui,
        options,
        question_visibility_clock.clone(),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                if phase == 3 {
                    assert!(!text.contains("Refresh the chat"), "{text}");
                }
                assert!(
                    !text.contains("declared error") && !text.contains("private detail"),
                    "{text}"
                );
                let keys: &[&str] = match phase {
                    0 if text.contains("Native transcript")
                        && (!text.contains("esc interrupt") && !text.contains("Ready"))
                        && ui.textarea.borrow().is_some() =>
                    {
                        if double {
                            &["d"]
                        } else {
                            &[]
                        }
                    }
                    1 if ui
                        .textarea
                        .borrow()
                        .as_ref()
                        .is_some_and(|t| t.text() == if double { "d" } else { "" }) =>
                    {
                        visible.store(true, std::sync::atomic::Ordering::SeqCst);
                        ui.data.set_online(false);
                        ui.data.set_online(true);
                        let location = ui.data.read(|state| state.default_location().clone());
                        drop(ui.data.form_sync(&location));
                        &[]
                    }
                    2 if !text.contains("asks:")
                        && text.contains("Which notebook?")
                        && text.contains("dismiss") =>
                    {
                        question_visibility_clock.advance(Duration::from_millis(700));
                        if double {
                            &["escape", "escape"]
                        } else {
                            &["escape"]
                        }
                    }
                    3 if error.is_some_and(|message| text.contains(message)) => {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    3 if error.is_none()
                        && !text.contains("dismiss")
                        && !text.contains("asks:")
                        && ui.textarea.borrow().is_some()
                        && ui.data.read(|s| s.forms(SESSION, None).is_empty()) =>
                    {
                        &["x", "enter"]
                    }
                    4 if sent.get() == 1 => {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                eprintln!("phase {phase}");
                phase += 1;
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                    cx.app().request_redraw();
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(10), |cx| cx.quit());
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(done.get(), "{:?}", peer.decisions);
    assert_eq!(peer.decisions.len(), 1);
    assert_eq!(peer.decisions[0]["requestId"], "frm_question");
    assert_eq!(
        peer.decisions[0]["answer"],
        json!({"kind":"question","answer":{"kind":"declined"}})
    );
    if error.is_none() {
        assert_eq!(peer.prompts, [json!(if double { "dx" } else { "x" })]);
    }
}

#[test]
fn startup_mixed_requests_mount_the_question_at_phone_width() {
    crate::shell_schedule::one_worker!();
    struct MixedRequests;
    impl relay_server::Script for MixedRequests {
        fn take_hold(&mut self) -> bool {
            false
        }
        fn reply(&mut self, name: &str, _: &Value) -> Option<Value> {
            if name != "session_approvals_list" {
                return None;
            }
            let approval = |id| {
                json!({"kind":"providerApproval","requestId":id,"title":"Run the test suite",
                "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]})
            };
            Some(
                json!({"status":"ready","items":[approval("one"),approval("two"),
                {"kind":"providerQuestion","requestId":"frm_question","prompt":"Which notebook?",
                 "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]}]}),
            )
        }
    }
    let app = opentui::app::App::headless(opentui::app::HeadlessOptions {
        width: 48,
        height: 30,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut MixedRequests))
    });
    let options = CliOptions {
        session: Some(SESSION.parse().unwrap()),
        workspace: Some(WORKSPACE.parse().unwrap()),
        machine: None,
    };
    let seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let mounted = seen.clone();
    let result = run_with_stream(
        app,
        ui,
        options,
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                if frame.text().contains("Which notebook?")
                    && ui.keymap.mode() == opencode_tui::routes::session::form::FORM_MODE
                {
                    assert_eq!(ui.data.read(|state| state.forms(SESSION, None).len()), 1);
                    assert!(!frame.text().contains("asks:"), "{}", frame.text());
                    mounted.set(true);
                    cx.quit();
                }
            });
        },
    );
    assert_eq!(result, Ok(()));
    server.join().unwrap();
    assert!(seen.get());
}
