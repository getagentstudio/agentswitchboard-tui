use super::{App, Arc, Cell, FIRST, Rc, Route, TabCalls, WATCHDOG, json, serve_tabs};

#[test]
fn a_side_question_forks_once_and_sends_only_in_the_child() {
    exercise(false, false)
}
#[test]
fn enter_reopens_a_closed_chat_before_submitting_the_draft_once() {
    exercise(true, false)
}
#[test]
fn refused_reopen_keeps_the_draft_without_an_extra_prompt() {
    exercise(true, true);
}
fn exercise(reopen: bool, refuse_reopen: bool) {
    use crate::shell_assembly::{ShutdownGuard, SwitchboardTransport, run_shell};
    use agentstudio_test_support::ManualLinkClock;
    use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
    use opentui::input::{Event, KeyCode, KeyEvent, Modifiers};
    let app = App::headless(opentui::app::HeadlessOptions {
        width: 76,
        height: 30,
        ..Default::default()
    })
    .unwrap();
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(std::sync::Mutex::new(TabCalls {
        no_approvals: true,
        refuse_reopen,
        ..Default::default()
    }));
    let server = runtime.spawn(serve_tabs(relay, calls.clone()));
    let (mux, driver) = Fd3MuxClient::new(stream);

    let clock = Arc::new(ManualLinkClock::new());
    let transport = Arc::new(
        SwitchboardTransport::new(
            Arc::new(Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)))),
            clock.clone(),
            Arc::new(|| uuid::Uuid::now_v7().to_string()),
            Default::default(),
        )
        .unwrap(),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    assert!(runtime.block_on(transport.refresh_sessions()));
    assert!(runtime.block_on(transport.open_session(FIRST)));
    let done = Rc::new(Cell::new(false));
    let finished = done.clone();
    let copied = Rc::new(Cell::new(false));
    let wrote = copied.clone();
    app.on_headless_write(move |_, write| {
        if matches!(write, opentui::app::HeadlessWrite::Clipboard(_)) {
            wrote.set(true)
        }
    });
    app.set_timeout(WATCHDOG, |cx| {
        let frame = cx.app().capture().unwrap();
        for y in 0..frame.height {
            eprintln!("{}", frame.row(y));
        }
        cx.quit();
    });
    let resume = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let observed = calls.clone();
    let exercise = |tui: &Rc<opencode_tui::Tui>| {
        let weak = tui.weak();
        let mut phase = 0;
        tui.app.on_headless_frame(move |cx, frame| {
            let tui = weak.upgrade().unwrap();
            let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            let type_text = |app: &App, text: &str| {
                for c in text.chars() {
                    app.dispatch(Event::Key(KeyEvent::new(KeyCode::Char(c), Modifiers::NONE)));
                }
            };
            let key = |app: &App, name: &str| {
                app.dispatch(Event::Key(KeyEvent::from_shortcut(name).unwrap()))
            };
            match phase {
                0 if reopen && screen.contains("Transcript ses_one") => {
                    phase = 10;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/close");
                        key(cx.app(), "enter");
                    });
                }
                10 if screen.contains("Enter opens it again.") => {
                    phase = 11;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "continue here");
                        key(cx.app(), "enter");
                    });
                }
                11 if refuse_reopen && screen.contains("That turn has already ended.") => {
                    assert_eq!(
                        tui.textarea.borrow().as_ref().unwrap().text(),
                        "continue here"
                    );
                    assert!(screen.contains("Enter opens it again."));
                    assert!(!screen.contains("UnexpectedStatus"));
                    finished.set(true);
                    cx.quit();
                }
                11 if observed.lock().unwrap().actions.len() == 3
                    && !screen.contains("Enter opens it again.") =>
                {
                    finished.set(true);
                    cx.quit();
                }
                0 if screen.contains("Transcript ses_one") && tui.local.catalog_ready() => {
                    phase = 20;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/echo");
                    });
                }
                20 if screen.contains("/echo-tag") && screen.contains("Repeat a tag") => {
                    phase = 21;
                    cx.app().defer(move |cx| key(cx.app(), "enter"));
                }
                21 if screen.contains("No command or skill called /echo.") => {
                    assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(), "/echo");
                    assert!(observed.lock().unwrap().actions.is_empty());
                    assert!(!screen.contains("auto-mode-setup"));
                    let ui = tui.clone();
                    cx.app().defer(move |_| {
                        ui.keymap.dispatch("prompt.clear", None);
                    });
                    phase = 1;
                    let bindings: Vec<_> = tui
                        .keymap
                        .commands()
                        .into_iter()
                        .filter(|cmd| cmd.slash.as_ref().is_some_and(|slash| slash.name == "btw"))
                        .map(|cmd| cmd.id)
                        .collect();
                    assert_eq!(bindings, ["switchboard.btw"]);
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/btw");
                        key(cx.app(), "enter");
                    });
                }
                1 if screen.contains("Write your question after /btw.") => {
                    assert!(observed.lock().unwrap().actions.is_empty());
                    assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(), "/btw");
                    phase = 2;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), " quick question");
                        key(cx.app(), "enter");
                    });
                }
                2 if screen.contains("Transcript ses_two")
                    && observed.lock().unwrap().actions.len() == 3 =>
                {
                    finished.set(true);
                    cx.quit();
                }
                _ => {}
            }
        });
    };
    run_shell(
        &app,
        transport,
        clock,
        Route::Session { id: FIRST.into() },
        resume,
        &guard,
        exercise,
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    assert!(done.get(), "lost side-chat input");
    assert!(!copied.get());
    let calls = calls.lock().unwrap();
    if refuse_reopen {
        assert_eq!(
            calls.actions,
            vec![
                json!({"kind":"closeSession"}),
                json!({"kind":"reopenSession"})
            ]
        );
        return;
    }
    assert_eq!(calls.actions.len(), 3);
    if reopen {
        assert_eq!(calls.actions[0]["kind"], "closeSession");
        assert_eq!(calls.actions[1]["kind"], "reopenSession");
        assert_eq!(calls.actions[2]["kind"], "autoPrompt");
        assert!(calls.actions[2].to_string().contains("continue here"));
        return;
    }
    assert_eq!(calls.actions[0], json!({"kind":"forkSession"}));
    assert_eq!(
        calls.actions[1],
        json!({"kind":"renameSession","title":"btw: quick question"})
    );
    assert_eq!(calls.actions[2]["kind"], "autoPrompt");
    assert!(calls.actions[2].to_string().contains("quick question"));
}
