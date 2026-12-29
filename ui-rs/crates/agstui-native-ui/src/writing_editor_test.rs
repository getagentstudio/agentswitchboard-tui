use super::*;
use opencode_tui::{Tui, dialogs::error_details};

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Scenario {
    Pop,
    List,
    Investigate,
    InvestigateFromChat,
    ClosedTabs,
}

#[test]
fn stash_pop_keeps_the_live_draft() {
    exercise_editor(Scenario::Pop);
}
#[test]
fn stash_list_keeps_the_live_draft() {
    exercise_editor(Scenario::List);
}
#[test]
fn investigate_keeps_the_home_draft() {
    exercise_editor(Scenario::Investigate);
}
#[test]
fn investigate_from_a_chat_keeps_an_unmounted_home_draft() {
    exercise_editor(Scenario::InvestigateFromChat);
}
#[test]
fn more_than_twenty_five_closed_tabs_keep_unsent_writing() {
    exercise_editor(Scenario::ClosedTabs);
}

fn exercise_editor(case: Scenario) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order: Order::Explicit,
            creates: vec![],
            prompts: vec![],
            uploads: 0,
        }),
        ..Default::default()
    }));
    let server = runtime.spawn(serve_tabs(relay, calls.clone()));
    let (mux, driver) = Fd3MuxClient::new(stream);
    let clock = Arc::new(ManualLinkClock::new());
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
    assert!(runtime.block_on(client.open_session(FIRST)));
    let report = crate::resume_report::ResumeReport::new(client.clone(), None, None);
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let mounted = move |ui: &Rc<Tui>| {
        let owner = ui.weak();
        let mut phase = 0;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = owner.upgrade().unwrap();
            let shown = frame.text();
            let home = matches!(&*ui.route(), Route::Home);
            match phase {
                0 if shown.contains("Transcript ses_one") && ui.local.catalog_ready() => {
                    if case == Scenario::Investigate {
                        phase = 1;
                        cx.app().defer(move |_| ui.navigate(Route::Home));
                    } else {
                        phase = 2;
                        cx.app().defer(move |_| {
                            ui.textarea
                                .borrow()
                                .as_ref()
                                .unwrap()
                                .set_text("current writing");
                        });
                    }
                }
                1 if home && ui.local.catalog_ready() => {
                    phase = 2;
                    cx.app().defer(move |_| {
                        ui.textarea
                            .borrow()
                            .as_ref()
                            .unwrap()
                            .set_text("current writing");
                    });
                }
                2 if shown.contains("current writing") => {
                    phase = 3;
                    cx.app().defer(move |_| match case {
                        Scenario::ClosedTabs => {
                            opencode_tui::tabs::close(&ui, Some(FIRST));
                            for index in 0..26 {
                                let id = format!("closed-{index}");
                                opencode_tui::tabs::open(&ui, &id);
                                opencode_tui::tabs::close(&ui, Some(&id));
                            }
                            ui.show_session(FIRST.into());
                        }
                        Scenario::Investigate | Scenario::InvestigateFromChat => {
                            if case == Scenario::InvestigateFromChat {
                                ui.prompt.drafts.save(
                                    None,
                                    Draft {
                                        prompt: json!({"text":"saved home","mode":"normal"}),
                                        cursor: 3,
                                    },
                                );
                            }
                            let owner = ui.weak();
                            ui.dialogs.replace(
                                move |cx| {
                                    error_details::view(
                                        &owner.upgrade().unwrap(),
                                        cx,
                                        error_details::Props {
                                            title: "Example problem".into(),
                                            source: None,
                                            error: "failure".into(),
                                            context: None,
                                            diagnostic_ref: None,
                                            on_back: Rc::new(|| {}),
                                        },
                                    )
                                },
                                None,
                                Default::default(),
                            );
                        }
                        Scenario::Pop | Scenario::List => {
                            ui.prompt.stash.push(
                                &ui,
                                json!({"text":"older writing","mode":"normal"}),
                                |result| result.unwrap(),
                            );
                            ui.keymap.dispatch(
                                if case == Scenario::Pop {
                                    "prompt.stash.pop"
                                } else {
                                    "prompt.stash.list"
                                },
                                None,
                            );
                        }
                    });
                }
                3 if case == Scenario::ClosedTabs && shown.contains("Transcript ses_one") => {
                    assert_eq!(editor_state(&ui).unwrap().0, "current writing");
                    done.set(true);
                    cx.quit();
                }
                3 if matches!(case, Scenario::Investigate | Scenario::InvestigateFromChat)
                    && shown.contains("Example problem") =>
                {
                    phase = 4;
                    cx.app().defer(|cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("i").unwrap()))
                    });
                }
                3 if case == Scenario::List && ui.dialogs.is_open() => {
                    phase = 4;
                    cx.app().defer(|cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                    });
                }
                3 if case == Scenario::List => panic!("the stash list must still open"),
                3 if case == Scenario::Pop => {
                    phase = 4;
                    cx.app().request_redraw();
                }
                4 if !ui.dialogs.is_open() => {
                    if case == Scenario::InvestigateFromChat {
                        assert!(home);
                        assert_eq!(editor_state(&ui).unwrap(), ("saved home".to_owned(), 3));
                        done.set(true);
                        cx.quit();
                        return;
                    }
                    assert_eq!(editor_state(&ui).unwrap().0, "current writing", "{case:?}");
                    if case != Scenario::Investigate {
                        assert!(
                            ui.toasts
                                .current()
                                .is_some_and(|toast| toast.message.contains("Clear the composer")),
                            "{shown}"
                        );
                        assert_eq!(ui.prompt.stash.list()[0]["prompt"]["text"], "older writing");
                    }
                    done.set(true);
                    cx.quit();
                }
                _ => {}
            }
        });
        ui.app.set_timeout(super::super::WATCHDOG, |cx| cx.quit());
    };
    run_with_adapter(
        &app,
        client.clone(),
        clock,
        Route::Session { id: FIRST.into() },
        report,
        client,
        mounted,
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    assert!(finished.get(), "{case:?}");
    assert!(
        calls
            .lock()
            .unwrap()
            .home
            .as_ref()
            .unwrap()
            .prompts
            .is_empty()
    );
}
