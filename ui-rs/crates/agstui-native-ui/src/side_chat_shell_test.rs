use super::{App, Arc, Cell, FIRST, Rc, Route, TabCalls, WATCHDOG, json, serve_tabs};

#[path = "side_chat_cases_test.rs"]
mod cases;
#[derive(Clone, Copy, PartialEq)]
enum Case {
    Typing,
    ForkEdit,
    ReopenEdit,
    ReopenPage,
    Erased,
    Activity,
    LostFork,
    Hidden,
    Search,
    Question,
    Background,
    Reopen,
    Skill,
    Menu,
    Elsewhere,
    Refused,
    Archive,
    Source,
    Uncertain,
    Full,
    Last,
}

fn exercise(case: Case) {
    let reopen = matches!(
        case,
        Case::ReopenEdit
            | Case::ReopenPage
            | Case::Reopen
            | Case::Refused
            | Case::Menu
            | Case::Elsewhere
            | Case::Skill
    );
    let refuse_reopen = case == Case::Refused;
    let (page_started, page_received) = tokio::sync::oneshot::channel();
    let (page_resume, page_wait) = tokio::sync::oneshot::channel();
    let (started, received) = tokio::sync::oneshot::channel();
    let (answer, waiting) = tokio::sync::oneshot::channel();
    use crate::shell_assembly::{ShutdownGuard, SwitchboardTransport, run_shell};
    use agentstudio_test_support::ManualLinkClock;
    use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
    use opentui::input::{Event, KeyCode, KeyEvent, Modifiers};
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width: 76,
        height: 30,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let clock = Arc::new(ManualLinkClock::new());
    let calls = Arc::new(std::sync::Mutex::new(TabCalls {
        activity: (case == Case::Activity).then(|| {
            super::background_tabs::ActivityScript::new(
                clock.clone(),
                super::background_tabs::Timeline::Turn,
            )
        }),
        fork_unknown: case == Case::LostFork,
        child_hidden: case == Case::Hidden,
        hold_reopen_page: (case == Case::ReopenPage).then_some((page_started, page_wait)),
        no_approvals: true,
        external_close: case == Case::Elsewhere,
        lost_question: (case == Case::Uncertain).then(String::new),
        hold_fork: (matches!(
            case,
            Case::Background | Case::Typing | Case::Erased | Case::ForkEdit | Case::ReopenEdit
        ))
        .then_some((started, waiting)),
        refuse_reopen,
        ..Default::default()
    }));
    let server = runtime.spawn(serve_tabs(relay, calls.clone()));
    let (mux, driver) = Fd3MuxClient::new(stream);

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
    let connection = transport.clone();
    let parent = transport.read_chat(|_, _, _, _, _, target| target.unwrap().clone());
    let timer = clock.clone();
    let exercise = |tui: &Rc<opencode_tui::Tui>| {
        let weak = tui.weak();
        if matches!(
            case,
            Case::Background | Case::Typing | Case::Erased | Case::ForkEdit | Case::ReopenEdit
        ) {
            let window = tui.weak();
            tui.app.spawn(received, move |_, result| {
                result.unwrap();
                let ui = window.upgrade().unwrap();
                if matches!(case, Case::ForkEdit | Case::ReopenEdit) {
                    if case == Case::ForkEdit {
                        ui.dialogs.clear();
                    }
                    for key in ["z", "backspace"] {
                        ui.app
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                    answer.send(()).unwrap();
                    return;
                }
                // The first fork is held at the relay. Enter must leave this second draft intact.
                for c in "/btw another".chars() {
                    ui.app
                        .dispatch(Event::Key(KeyEvent::new(KeyCode::Char(c), Modifiers::NONE)));
                }
                ui.app
                    .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                assert_eq!(
                    ui.textarea.borrow().as_ref().unwrap().text(),
                    "/btw another"
                );
                match case {
                    Case::Background => ui.navigate(Route::Home),
                    Case::Erased => {
                        ui.keymap.dispatch("prompt.clear", None);
                    }
                    _ => {}
                }
                answer.send(()).unwrap();
            });
        }
        let reading = Rc::new(Cell::new(false));
        if case == Case::ReopenPage {
            let gate = reading.clone();
            tui.app.spawn(page_received, move |cx, result| {
                result.unwrap();
                gate.set(true);
                cx.app().request_redraw();
            });
        }
        let mut release = Some(page_resume);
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
            if case==Case::ReopenPage && reading.get() && let Some(resume)=release.take(){
                assert_eq!(observed.lock().unwrap().actions.len(),2);
                assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(),"continue here");
                eprintln!("return page held, prompt still in editor");
                cx.app().defer(move |_|resume.send(()).unwrap());
            }
            if case == Case::Activity {
                eprintln!("activity phase={phase} samples={:?} busy={} unread={} attention={} notice={} transcript={}", observed.lock().unwrap().activity,tui.tabs.status(&tui,FIRST).runs(),tui.tabs.status(&tui,FIRST).unread.is_some(),tui.tabs.status(&tui,FIRST).attention.is_some(),screen.contains("needs you"), screen.contains("Transcript ses_two"));
                if super::background_tabs::advance(cx.app(), tui, &screen, &mut phase, &timer) {
                    finished.set(true);
                    cx.quit();
                }
                return;
            }
            match phase {
                2 if (case == Case::LostFork && screen.contains("isn't known yet"))
                    || (case == Case::Hidden && screen.contains("was made but")) =>
                {
                    assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(), "");
                    finished.set(true);
                    cx.quit();
                }
                0 if case == Case::Search
                    && screen.contains("Transcript ses_one")
                    && tui.local.catalog_ready() =>
                {
                    phase = 60;
                    cx.app().defer(move |cx| {
                        tui.keymap.dispatch("switchboard.search",None);
                        type_text(cx.app(), "build");
                    });
                }
                60 if screen.contains("Search sessions") && screen.contains("build") => {
                    assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(), "");
                    finished.set(true);
                    cx.quit();
                }
                0 if case == Case::Search => {}
                0 if matches!(case, Case::Full | Case::ForkEdit | Case::Last)
                    && screen.contains("Transcript ses_one")
                    && tui.local.catalog_ready() =>
                {
                    phase = if matches!(case, Case::Full | Case::ForkEdit) {
                        50
                    } else {
                        31
                    };
                    cx.app().defer(move |cx| {
                        type_text(
                            cx.app(),
                            if matches!(case, Case::Full | Case::ForkEdit) {
                                "/fork"
                            } else {
                                "/archive"
                            },
                        );
                        key(cx.app(), "enter");
                    });
                }
                50 if screen.contains("Create a new session") => {
                    phase = 51;
                    cx.app().defer(move |cx| key(cx.app(), "enter"));
                }
                51 if case == Case::ForkEdit
                    && (screen.contains("Fork ready") || screen.contains("Transcript ses_two")) =>
                {
                    assert_eq!(tui.tabs.current(&tui).as_deref(), Some(FIRST));
                    assert!(tui.tabs.open_ids(&tui).iter().any(|id| id == "ses_two"));
                    finished.set(true);
                    cx.quit();
                }
                51 if screen.contains("Transcript ses_two")
                    && screen.contains("Forked from ses_one.") =>
                {
                    finished.set(true);
                    cx.quit();
                }
                0 if case == Case::Menu
                    && screen.contains("Transcript ses_one")
                    && tui.local.catalog_ready() =>
                {
                    phase = 60;
                    cx.app().defer(move |cx| {
                        key(cx.app(), "ctrl+p");
                        type_text(cx.app(), "open chat again");
                    });
                }
                60 if screen.contains("open chat again") => {
                    assert!(!screen.contains("Close chat"), "{screen}");
                    phase = 61;
                    cx.app().defer(move |cx| key(cx.app(), "enter"));
                }
                61 if tui.dialogs.is_open() && screen.contains("open chat again") => {
                    phase = 62;
                    cx.app().defer(move |cx| key(cx.app(), "escape"));
                }
                62 if !tui.dialogs.is_open() => {
                    assert!(observed.lock().unwrap().actions.is_empty());
                    phase = 10;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/close");
                        key(cx.app(), "enter");
                    });
                }
                0 if case == Case::Elsewhere
                    && screen.contains("Transcript ses_one")
                    && tui.local.catalog_ready() =>
                {
                    phase = 10;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "first");
                        key(cx.app(), "enter");
                    });
                }
                0 if reopen
                    && screen.contains("Transcript ses_one")
                    && tui.local.catalog_ready() =>
                {
                    phase = 10;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/close");
                        key(cx.app(), "enter");
                    });
                }
                10 if matches!(case, Case::Menu | Case::Elsewhere)
                    && screen.contains("Enter to reopen.") =>
                {
                    // This prompt was refused. Wait for the vendor's failure callback
                    // to restore it before simulating the user's deliberate clear.
                    if case == Case::Elsewhere
                        && !tui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|a| a.text() == "first")
                    {
                        return;
                    }
                    phase = if case == Case::Menu { 63 } else { 64 };
                    let ui = tui;
                    cx.app().defer(move |cx| {
                        ui.toasts.dismiss();
                        if case == Case::Menu {
                            key(cx.app(), "ctrl+p");
                            type_text(cx.app(), "open chat again");
                        } else {
                            ui.keymap.dispatch("prompt.clear", None);
                            assert_eq!(ui.textarea.borrow().as_ref().unwrap().text(), "");
                            key(cx.app(), "enter");
                        }
                    });
                }
                63 if screen.contains("No results found") => {
                    panic!(
                        "reopen should be searchable, commands: {:?}",
                        tui.keymap
                            .commands()
                            .iter()
                            .filter(|c| c.id.contains("reopen") || c.id.contains("close"))
                            .map(|c| (&c.id, &c.title))
                            .collect::<Vec<_>>()
                    );
                }
                63 if screen.contains("Open chat again") => {
                    phase = 64;
                    cx.app().defer(move |cx| key(cx.app(), "enter"));
                }
                64 if !screen.contains("Enter to reopen.")
                    && connection.connection().live()
                    && observed.lock().unwrap().observations.len() >= 2 =>
                {
                    assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(), "");
                    phase = 11;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "continue here");
                        key(cx.app(), "enter");
                    });
                }
                10 if screen.contains("Enter to reopen.") => {
                    phase = 11;
                    cx.app().defer(move |cx| {
                        type_text(
                            cx.app(),
                            if case == Case::Skill {
                                "/echo-tag continue here"
                            } else {
                                "continue here"
                            },
                        );
                        key(cx.app(), "enter");
                    });
                }
                11 if case == Case::ReopenEdit
                    && screen.contains("Not sent")
                    && !screen.contains("Enter to reopen.")
                    && observed.lock().unwrap().observations.len() >= 2 =>
                {
                    assert_eq!(
                        tui.textarea.borrow().as_ref().unwrap().text(),
                        "continue here"
                    );
                    finished.set(true);
                    cx.quit();
                }
                11 if refuse_reopen && screen.contains("That turn has already ended.") => {
                    // The toast can paint before the composer receives its wake.
                    if tui.toasts.current().is_some(){cx.app().defer(move |_|tui.toasts.dismiss());return;}
                    assert_eq!(
                        tui.textarea.borrow().as_ref().unwrap().text(),
                        "continue here"
                    );
                    assert!(!screen.contains("Enter to reopen."));
                    assert!(!screen.contains("UnexpectedStatus"));
                    finished.set(true);
                    cx.quit();
                }
                11 if screen.contains("Answer after reopen")
                    && observed.lock().unwrap().actions.len() == 3
                    && !screen.contains("Enter to reopen.") =>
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
                    cx.app().defer(move |cx| {key(cx.app(),"escape");key(cx.app(),"enter");});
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
                    assert!(!tui.keymap.commands().iter().any(|cmd|cmd.slash.as_ref().is_some_and(|slash|slash.name=="btw")));
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/btw");
                        key(cx.app(), "escape");
                        key(cx.app(), "enter");
                    });
                }
                1 if screen.contains("No command or skill called /btw.") => {
                    assert!(observed.lock().unwrap().actions.is_empty());
                    assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(), "/btw");
                    phase = 2;
                    // The owner retired slash access. Exercise the underlying fork lifecycle
                    // directly to retain lost-reply, archive and concurrent-edit coverage.
                    let ui=tui;
                    let target=parent.clone();
                    cx.app().defer(move |_| {
                        ui.keymap.dispatch("prompt.clear",None);
                        cases::exercise_internal_fork(&ui,target);
                    });
                }
                2 if matches!(case, Case::Typing | Case::Erased)
                    && screen.contains("Side chat ready") =>
                {
                    assert_eq!(tui.tabs.current(&tui).as_deref(), Some(FIRST));
                    assert_eq!(
                        tui.textarea.borrow().as_ref().unwrap().text(),
                        if case == Case::Typing {
                            "/btw another"
                        } else {
                            ""
                        }
                    );
                    assert!(tui.tabs.open_ids(&tui).iter().any(|id| id == "ses_two"));
                    finished.set(true);
                    cx.quit();
                }
                2 if case == Case::Uncertain && screen.contains("It may have been sent.") => {
                    assert!(
                        tui.textarea
                            .borrow()
                            .as_ref()
                            .is_none_or(|area| area.text().is_empty())
                    );
                    tui.toasts.dismiss();
                    cx.app().request_redraw();
                }
                2 if matches!(
                    case,
                    Case::Background
                        | Case::Typing
                        | Case::Erased
                        | Case::ForkEdit
                        | Case::ReopenEdit
                ) && matches!(&*tui.route(), Route::Home)
                    && observed.lock().unwrap().actions.len() == 3 =>
                {
                    // The child can publish its confirmed rename before the
                    // submit reply. Its title belongs on the tab strip only.
                    let strip = frame.row(0);
                    let body = (1..frame.height).map(|y| frame.row(y)).collect::<String>();
                    assert!(!body.contains("quick question"), "unexpected question on Home: {screen}");
                    assert!(tui.textarea.borrow().as_ref().is_some_and(|field|field.text().is_empty()), "Home inherited a draft: {screen}");
                    if strip.contains("quick question") {
                        assert_eq!(strip.matches("quick question").count(), 1);
                        assert!(strip.contains("btw: quick question"), "{strip}");
                        assert!(tui.tabs.open_ids(&tui).iter().any(|id|id==super::SECOND));
                    }
                    finished.set(true);
                    cx.quit();
                }
                2 if screen.contains("Forked from ses_one.")
                    && screen.contains("Transcript ses_two")
                    && observed.lock().unwrap().actions.len() == 3 =>
                {
                    match case {
                        Case::Uncertain => {
                            assert!(tui.textarea.borrow().as_ref().unwrap().text().is_empty());
                            assert_eq!(observed.lock().unwrap().status_asked, 0);
                            phase = 40;
                            timer.advance(std::time::Duration::from_secs(1));
                        }
                        Case::Archive => {
                            phase = 31;
                            cx.app().defer(move |cx| {
                                type_text(cx.app(), "/archive");
                                key(cx.app(), "enter");
                            });
                        }
                        Case::Source => {
                            phase = 33;
                            cx.app().defer(move |_| {
                                tui.keymap.dispatch("switchboard.open_source", None);
                            });
                        }
                        Case::Background
                        | Case::Typing
                        | Case::Erased
                        | Case::ForkEdit
                        | Case::ReopenEdit => panic!("stole the new tab"),
                        _ => {
                            finished.set(true);
                            cx.quit();
                        }
                    }
                }
                40 if tui
                    .textarea
                    .borrow()
                    .as_ref()
                    .is_some_and(|area| area.text() == "quick question") =>
                {
                    assert_eq!(observed.lock().unwrap().status_asked, 1);
                    assert_eq!(tui.tabs.current(&tui).as_deref(), Some("ses_two"));
                    finished.set(true);
                    cx.quit();
                }
                31 if case == Case::Last && screen.contains("Archive this chat?") => {
                    assert!(screen.contains("It can't go on after that."));
                    phase = 70;
                    cx.app().defer(move |cx| key(cx.app(), "escape"));
                }
                70 if !tui.dialogs.is_open() => {
                    assert!(observed.lock().unwrap().actions.is_empty());
                    assert_eq!(tui.tabs.current(&tui).as_deref(), Some(FIRST));
                    phase = 71;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/archive");
                        key(cx.app(), "enter");
                    });
                }
                31 | 71 if screen.contains("Archive this chat?") => {
                    phase = 32;
                    cx.app().defer(move |cx| {
                        key(cx.app(), "enter");
                    });
                }
                32 if case == Case::Last
                    && screen.contains("Archived.")
                    && matches!(&*tui.route(), Route::Home) =>
                {
                    assert!(tui.tabs.open_ids(&tui).is_empty());
                    assert!(!screen.contains("Ready"));
                    finished.set(true);
                    cx.quit();
                }
                32 if screen.contains("Archived.") && screen.contains("Transcript ses_one") => {
                    assert!(!tui.tabs.open_ids(&tui).iter().any(|id| id == "ses_two"));
                    assert_eq!(screen.matches("Archived.").count(), 1);
                    finished.set(true);
                    cx.quit();
                }
                33 if screen.contains("Transcript ses_one") => {
                    assert_eq!(tui.tabs.current(&tui).as_deref(), Some(FIRST));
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
    cases::assert_calls(&calls.lock().unwrap(), case, reopen, refuse_reopen);
}
