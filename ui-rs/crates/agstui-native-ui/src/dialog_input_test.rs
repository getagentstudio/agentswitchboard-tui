use super::{App, Arc, Cell, FIRST, Rc, Route, TabCalls, Tui, WATCHDOG, serve_tabs};
use crate::shell_assembly::{ShutdownGuard, SwitchboardTransport, run_shell};
use agentstudio_test_support::ManualLinkClock;
use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
use opentui::input::{Event, KeyCode, KeyEvent, Modifiers};
use std::sync::Mutex;

pub(super) fn shell(
    calls: TabCalls,
    exercise: impl FnOnce(
        &Rc<Tui>,
        Arc<SwitchboardTransport>,
        Arc<Mutex<TabCalls>>,
        Arc<ManualLinkClock>,
    ),
) {
    shell_at(calls, Route::Session { id: FIRST.into() }, exercise);
}
pub(super) fn shell_at(
    calls: TabCalls,
    route: Route,
    exercise: impl FnOnce(
        &Rc<Tui>,
        Arc<SwitchboardTransport>,
        Arc<Mutex<TabCalls>>,
        Arc<ManualLinkClock>,
    ),
) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width: 120,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(calls));
    let peer = runtime.spawn(serve_tabs(relay, calls.clone()));
    let (mux, driver) = Fd3MuxClient::new(stream);
    let clock = calls
        .lock()
        .unwrap()
        .activity
        .as_ref()
        .map(|script| script.clock.clone())
        .unwrap_or_default();
    let client = Arc::new(
        SwitchboardTransport::new(
            Arc::new(Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)))),
            clock.clone(),
            Arc::new(|| uuid::Uuid::now_v7().to_string()),
            Default::default(),
        )
        .unwrap(),
    );
    let guard = ShutdownGuard::monitor(&runtime, client.clone(), driver);
    assert!(runtime.block_on(client.refresh_sessions()));
    if let Route::Session { id } = &route {
        assert!(runtime.block_on(client.open_session(id.as_str())));
    }
    let expired = Rc::new(Cell::new(false));
    let timeout = expired.clone();
    app.set_timeout(WATCHDOG, move |cx| {
        timeout.set(true);
        let frame = cx.app().capture().unwrap();
        for y in 0..frame.height {
            eprintln!("{}", frame.row(y).trim_end());
        }
        cx.quit();
    });
    let resume = crate::resume_report::ResumeReport::new(client.clone(), None, None);
    run_shell(
        &app,
        client.clone(),
        clock.clone(),
        route,
        resume,
        &guard,
        |tui| exercise(tui, client, calls, clock),
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    peer.abort();
    assert!(
        !expired.get(),
        "native shell did not complete the expected interaction"
    );
}
fn key(app: &App, name: &str) {
    app.dispatch(Event::Key(KeyEvent::from_shortcut(name).unwrap()));
}
pub(super) fn type_text(app: &App, text: &str) {
    for c in text.chars() {
        app.dispatch(Event::Key(KeyEvent::new(KeyCode::Char(c), Modifiers::NONE)));
    }
}
fn draft(ui: &Tui) -> String {
    ui.textarea.borrow().as_ref().unwrap().text()
}
#[test]
fn question_keys_survive_one_burst() {
    for text in ["v1.0", "a1b2", "1a word"] {
        answer(text, true);
    }
}
#[test]
fn question_keys_survive_refresh_between_letters() {
    for text in ["v1.0", "a1b2", "1a word"] {
        answer(text, false);
    }
}
fn answer(text: &'static str, burst: bool) {
    shell(
        TabCalls {
            question_reads: Some(0),
            ..Default::default()
        },
        move |ui, source, calls, clock| {
            let weak = ui.weak();
            let mut phase = 0;
            let mut sent = 0;
            let mut before = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let shown = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let state = calls.lock().unwrap();
                assert!(state.attempts.is_empty() && state.actions.is_empty());
                match phase {
                    0 if shown.contains("Review requests") => {
                        phase = 1;
                        cx.app().defer(|cx| {
                            crate::shell_schedule::tap_word(cx.app(), "Review requests")
                        });
                    }
                    1 if shown.contains("Question 1 of 1") => {
                        clock.advance(std::time::Duration::from_millis(700));
                        phase = 2;
                        sent = if burst { text.len() } else { 1 };
                        let first = text.get(..sent).unwrap();
                        cx.app().defer(move |cx| {
                            type_text(cx.app(), first);
                        });
                    }
                    2 if (0..frame.height).any(|y| {
                        frame.row(y).trim().trim_matches('│').trim()
                            == text.get(..sent).unwrap().trim_end()
                    }) =>
                    {
                        assert_eq!(draft(&ui), "");
                        before = state.question_reads.unwrap();
                        phase = 3;
                        let reader = source.clone();
                        ui.app
                            .spawn(async move { reader.refresh_approvals().await }, |cx, ()| {
                                cx.app().request_redraw()
                            });
                    }
                    3 if state.question_reads.unwrap() > before
                        && (0..frame.height).any(|y| {
                            frame.row(y).trim().trim_matches('│').trim()
                                == text.get(..sent).unwrap().trim_end()
                        }) =>
                    {
                        assert_eq!(draft(&ui), "");
                        if sent == text.len() {
                            cx.quit();
                            return;
                        }
                        let letter = text.get(sent..sent + 1).unwrap();
                        sent += 1;
                        phase = 2;
                        cx.app().defer(move |cx| type_text(cx.app(), letter));
                    }
                    _ => {}
                }
            });
        },
    );
}
#[test]
fn backspace_in_fresh_search_leaves_composer_alone() {
    shell(
        TabCalls {
            no_approvals: true,
            ..Default::default()
        },
        |ui, _, _, _| {
            let weak = ui.weak();
            let mut sent = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let shown = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                if !sent && shown.contains("Transcript ses_one") && ui.local.catalog_ready() {
                    sent = true;
                    cx.app().defer(|cx| {
                        type_text(cx.app(), "draft");
                        crate::shell_schedule::tap_word(cx.app(), "Search");
                        key(cx.app(), "backspace");
                        type_text(cx.app(), "lookup");
                    });
                } else if shown.contains("Search sessions") && shown.contains("lookup") {
                    assert_eq!(draft(&ui), "draft");
                    cx.quit();
                }
            });
        },
    );
}

#[test]
fn background_wait_has_a_distinct_sign_and_ctrl_c_exits_after_picker_close() {
    let sent = Rc::new(Cell::new(false));
    let finished = sent.clone();
    shell(
        TabCalls {
            activity: Some(super::background_tabs::ActivityScript::new(
                Arc::default(),
                super::background_tabs::Timeline::InitiallyUnknown,
            )),
            no_approvals: true,
            ..Default::default()
        },
        move |ui, _, calls, clock| {
            let weak = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let shown = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let tabs = frame.row(0);
                match phase {
                    0 if shown.contains("Transcript ses_one") => {
                        cx.app()
                            .defer(move |_| ui.show_session(super::SECOND.into()));
                    }
                    1 if shown.contains("Transcript ses_two")
                        && tabs.contains("– ses_one")
                        && calls.lock().unwrap().activity.as_ref().unwrap().reads > 0 =>
                    {
                        assert!(!tabs.contains('?'), "{tabs}");
                        clock.advance(std::time::Duration::from_secs(4));
                    }
                    2 if shown.contains("needs you") && tabs.contains('?') => {
                        assert!(!tabs.contains("– ses_one"), "{tabs}");
                        cx.app()
                            .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "needs you"));
                    }
                    3 if shown.contains("Enter switch") => {
                        cx.app().defer(|cx| key(cx.app(), "escape"))
                    }
                    4 if !ui.dialogs.is_open()
                        && !shown.contains("Enter switch")
                        && shown.contains("needs you") =>
                    {
                        assert_eq!(draft(&ui), "");
                        assert!(ui.tabs.status(&ui, FIRST).attention.is_some());
                        finished.set(true);
                        cx.app().defer(|cx| key(cx.app(), "ctrl+c"));
                    }
                    _ => return,
                }
                phase += 1;
            });
        },
    );
    assert!(sent.get());
}

#[test]
fn escape_and_ctrl_c_need_a_picker_close_between_them() {
    use opentui::input::{Input, Parser};
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let mut parser = Parser::standalone().unwrap();
    let mut events = vec![];
    parser.feed(b"\x1b\x03", app.now(), &mut events).unwrap();
    eprintln!("adjacent picker close and exit: {events:?}");
    assert_eq!(events.len(), 1);
    assert!(
        !matches!(events.first(),Some(Input::Event(Event::Key(k))) if k.matches("ctrl+c")||k.matches("escape"))
    );
    events.clear();
    parser.feed(b"\x1b", app.now(), &mut events).unwrap();
    let at = parser.deadline().unwrap();
    parser.expire(at, &mut events).unwrap();
    parser.feed(b"\x03", at, &mut events).unwrap();
    assert!(
        matches!(events.as_slice(),[Input::Event(Event::Key(close)),Input::Event(Event::Key(quit))] if close.matches("escape")&&quit.matches("ctrl+c")),
        "{events:?}"
    );
}

#[test]
fn refused_newest_shows_a_stable_row_and_tap_refreshes_without_changing_follow() {
    shell(
        TabCalls {
            oversized_newest: true,
            ..Default::default()
        },
        |ui, _, calls, _| {
            let mut refreshed = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let mut calls = calls.lock().unwrap();
                assert!(
                    !screen.contains("Connection lost") && !screen.contains("Trying again"),
                    "{screen}"
                );
                if !refreshed
                    && screen.contains("The newest message is too large to show here.")
                    && screen.contains("Ready")
                    && screen.contains("Review requests")
                {
                    assert_eq!(calls.pages.len(), 1);
                    assert!(screen.contains("Refresh"));
                    calls.oversized_newest = false;
                    refreshed = true;
                    cx.app()
                        .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "Refresh"));
                } else if refreshed && screen.contains("Transcript ses_one") {
                    assert!(!screen.contains("too large"));
                    assert_eq!(calls.observations.len(), 1);
                    assert_eq!(calls.pages.len(), 2);
                    cx.quit();
                }
            });
        },
    );
}

#[test]
fn next_question_field_keeps_keys_and_tab_preserves_each_answer() {
    use serde_json::json;
    for count in [2, 3, 4] {
        let fields=(1..=count).map(|id| if count==4 && id==2 {
            json!({"kind":"singleChoice","fieldId":id,"label":"Pick","options":[{"optionId":1,"label":"One"}],"required":true})
        } else {json!({"kind":"text","fieldId":id,"label":"Name","required":true})}).collect::<Vec<_>>();
        shell(
            TabCalls {
                question_reads: Some(0),
                question_fields: Some(json!(fields)),
                ..Default::default()
            },
            move |ui, _, calls, clock| {
                let mut index = 0;
                let mut editing = false;
                ui.app.on_headless_frame(move |cx, frame| {
                    let shown = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                    if index == 0 && shown.contains("Review requests") {
                        index = 1;
                        cx.app().defer(|cx| {
                            crate::shell_schedule::tap_word(cx.app(), "Review requests")
                        });
                    } else if index == count + 1 && shown.contains("Review answers") {
                        assert!(calls.lock().unwrap().answers.is_empty());
                        index += 1;
                        cx.app().defer(|cx| key(cx.app(), "enter"));
                    } else if index > count + 1 {
                        if let Some(answer) = calls.lock().unwrap().answers.first() {
                            let wire = answer.to_string();
                            for id in 1..=count {
                                if count == 4 && id == 2 {
                                    assert!(wire.contains(r#""selectedOptionIds":[1]"#), "{wire}");
                                } else {
                                    assert!(wire.contains(&format!("field{id}")), "{wire}");
                                }
                            }
                            cx.quit();
                        }
                    } else if !editing
                        && index <= count
                        && shown.contains(&format!("Question {index} of {count}"))
                    {
                        if index == 1 {
                            clock.advance(std::time::Duration::from_millis(700));
                        } else {
                            assert!(
                                shown.contains(&format!("Question {index} of {count}")),
                                "{shown}"
                            );
                        }
                        editing = true;
                        cx.app().defer(move |cx| {
                            if count == 4 && index == 2 {
                                key(cx.app(), "down");
                            } else {
                                type_text(cx.app(), "field");
                                type_text(cx.app(), &index.to_string());
                            }
                        });
                    } else if editing
                        && (count == 4 && index == 2 || shown.contains(&format!("field{index}")))
                    {
                        editing = false;
                        let next = if index < count { "tab" } else { "enter" };
                        index += 1;
                        cx.app().defer(move |cx| key(cx.app(), next));
                    }
                });
            },
        );
    }
}

#[test]
fn agent_can_own_a_hidden_slash_name() {
    shell(
        TabCalls {
            no_approvals: true,
            ..Default::default()
        },
        |ui, _, calls, _| {
            let weak = ui.weak();
            let mut typed = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                if !typed && frame.text().contains("Transcript ses_one") && ui.local.catalog_ready()
                {
                    assert!(
                        !ui.keymap
                            .commands()
                            .iter()
                            .any(|c| c.slash.as_ref().is_some_and(|s| s.name == "diff"))
                    );
                    typed = true;
                    cx.app().defer(|cx| {
                        type_text(cx.app(), "/diff drafts");
                        key(cx.app(), "enter");
                    });
                } else if typed {
                    let recorded = calls.lock().unwrap();
                    if let Some(action) = recorded.actions.first() {
                        assert_eq!(action["kind"], "autoPrompt");
                        assert_eq!(action["parts"][0]["text"], "/diff drafts");
                        assert_eq!(recorded.actions.len(), 1);
                        cx.quit();
                    }
                }
            });
        },
    );
}

#[test]
fn plugin_manager_cannot_disable_the_switchboard_client() {
    shell(
        TabCalls {
            no_approvals: true,
            ..Default::default()
        },
        |ui, _, _, _| {
            let weak = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                match phase {
                    0 if screen.contains("Transcript ses_one") && ui.local.catalog_ready() => {
                        phase = 1;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "/plugins");
                            key(cx.app(), "enter");
                        });
                    }
                    1 if ui.dialogs.is_open() && screen.contains("Plugins") => {
                        phase = 2;
                        cx.app().defer(|cx| key(cx.app(), "ctrl+a"));
                    }
                    2 if screen.contains("Plugin management is disabled.") => {
                        assert!(
                            ui.plugins
                                .entries()
                                .iter()
                                .any(|e| e.id == agstui_switchboard_plugin::PLUGIN_ID
                                    && e.status == opencode_plugin::Status::Active)
                        );
                        assert!(!screen.contains("switchboard.agstui"));
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    );
}

#[test]
fn one_question_takes_one_enter() {
    shell(
        TabCalls {
            question_reads: Some(0),
            ..Default::default()
        },
        |ui, _, calls, clock| {
            let mut opened = false;
            let mut enters = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let shown = frame.text();
                assert!(!shown.contains("Review answers"));
                if !opened && shown.contains("Review requests") {
                    opened = true;
                    cx.app()
                        .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "Review requests"));
                } else if shown.contains("Question 1 of 1") && enters == 0 {
                    clock.advance(std::time::Duration::from_millis(700));
                    enters += 1;
                    cx.app().defer(|cx| {
                        type_text(cx.app(), "Maple");
                        key(cx.app(), "enter");
                    });
                } else if !calls.lock().unwrap().answers.is_empty() {
                    let peer = calls.lock().unwrap();
                    assert_eq!(enters, 1);
                    assert_eq!(peer.answers.len(), 1);
                    assert!(peer.answers[0].to_string().contains("Maple"));
                    cx.quit();
                }
            });
        },
    );
}

#[test]
fn clipboard_failure_is_plain_and_keeps_the_draft() {
    let capture = opencode_tui::features::links::testing::capture();
    capture
        .0
        .clipboard
        .borrow_mut()
        .push_back(opentui::native::ClipboardOutcome::Failed {
            code: 1,
            message: "Native platform clipboard operation failed".into(),
        });
    shell(
        TabCalls {
            no_approvals: true,
            ..Default::default()
        },
        |ui, _, _, _| {
            let mut pasted = false;
            let owner = ui.weak();
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = owner.upgrade().unwrap();
                if !pasted
                    && frame.text().contains("Transcript ses_one")
                    && ui.local.catalog_ready()
                {
                    pasted = true;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "keep");
                        ui.keymap.dispatch("prompt.paste", None);
                    });
                } else if pasted && frame.text().contains("clipboard") {
                    assert!(
                        frame.text().contains("Couldn’t read the clipboard"),
                        "{}",
                        frame.text()
                    );
                    assert_eq!(draft(&ui), "keep");
                    cx.quit();
                }
            });
        },
    );
}

#[path = "fork_choices_test.rs"]
mod fork_choices;

#[test]
fn known_central_loss_names_the_service() {
    shell(
        TabCalls {
            central_down: true,
            no_approvals: true,
            ..Default::default()
        },
        |ui, _, _, _| {
            ui.app.on_headless_frame(move |cx, frame| {
                let shown = frame.text();
                if shown.contains("Transcript ses_one")
                    && (shown.contains("Connection lost")
                        || shown.contains("Central can't be reached"))
                {
                    assert!(
                        shown.contains("Central can't be reached. This chat comes back by itself."),
                        "{shown}"
                    );
                    cx.quit();
                }
            });
        },
    );
}
