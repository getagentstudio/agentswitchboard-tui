//! Exercise the real prompt, provisional tab and FD 3 retry with independent
//! signals for the window, the create response and an old focus response.
use super::*;
use opencode_tui::Tui;
use tokio::sync::oneshot;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Scenario {
    WindowFirst,
    ReplyFirst,
    Refusal,
    LateFocus,
}

fn exercise_retry(case: Scenario) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let (creating, created) = oneshot::channel();
    let (answer, wait) = oneshot::channel();
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        hold_create: Some((creating, wait)),
        home: Some(StartPeer {
            order: if case == Scenario::Refusal {
                Order::Decline
            } else {
                Order::Retry
            },
            creates: vec![],
            prompts: vec![],
            uploads: 0,
        }),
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
    let resume = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let observed = calls.clone();
    let client = transport.clone();
    let mounted = move |tui: &Rc<Tui>| {
        let window = tui.weak();
        let started = Rc::new(Cell::new(false));
        let ready = started.clone();
        tui.app.spawn(created, move |cx, result| {
            result.unwrap();
            ready.set(true);
            cx.app().request_redraw();
        });
        let mut provisional = None;
        let mut release = Some(answer);
        let mut phase = 0;
        tui.app.on_headless_frame(move |cx, frame| {
            let tui = window.upgrade().unwrap();
            let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            let home = matches!(&*tui.route(), Route::Home);
            let reason = if case == Scenario::Refusal {
                "Only an owner"
            } else {
                "Press Enter"
            };
            let keys: &[&str] = match phase {
                0 if screen.contains("Transcript ses_one") => &["ctrl+x", "n"],
                1 if home && screen.contains("Claude · Auto") => &["g", "o", "enter"],
                2 if started.get()
                    && matches!(&*tui.route(), Route::Session { id } if id.as_str() != FIRST) =>
                {
                    if let Route::Session { id } = &*tui.route() {
                        provisional = Some(id.clone());
                    }
                    let answer = release.take().unwrap();
                    phase += 1;
                    cx.app().defer(move |_| {
                        if matches!(case, Scenario::WindowFirst | Scenario::LateFocus) {
                            // Deliver the draft and tab close while the POST is outstanding.
                            tui.prompt.drafts.save(
                                None,
                                Draft {
                                    prompt: json!({"text":"go","mode":"normal"}),
                                    cursor: 2,
                                },
                            );
                            opencode_tui::tabs::close(&tui, None);
                        }
                        answer.send(()).unwrap();
                    });
                    return;
                }
                3 if home
                    && screen.contains(reason)
                    && editor_state(&tui).is_some_and(|(text, _)| text == "go") =>
                {
                    assert!(!client.failed_start(provisional.as_ref().unwrap().as_str()));
                    assert_eq!(observed.lock().unwrap().focus, [FIRST]);
                    assert!(
                        client.home_is_current(),
                        "neighbour focus started before retry"
                    );
                    if case == Scenario::Refusal {
                        cx.quit();
                        return;
                    }
                    if case == Scenario::LateFocus {
                        phase += 1;
                        retry_during_focus(&tui, &client, &observed);
                        return;
                    }
                    &["enter"]
                }
                4 if screen.contains("Transcript ses_two") => {
                    cx.quit();
                    return;
                }
                _ => return,
            };
            phase += 1;
            cx.app().defer(move |cx| {
                for key in keys {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                }
            });
        });
    };
    run_with_adapter(
        &app,
        transport.clone(),
        clock,
        Route::Session { id: FIRST.into() },
        resume,
        transport,
        mounted,
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    let calls = calls.lock().unwrap();
    let peer = calls.home.as_ref().unwrap();
    if case == Scenario::Refusal {
        assert_eq!(peer.creates.len(), 1);
        assert!(peer.prompts.is_empty());
        assert_eq!(calls.focus, [FIRST]);
        return;
    }
    assert_eq!(peer.creates.len(), 2);
    assert!(peer.creates[0]["operationId"].is_string());
    assert_eq!(peer.creates[0], peer.creates[1]);
    assert_eq!(peer.prompts.len(), 1);
    assert_eq!(peer.prompts[0]["target"]["sessionId"], SECOND);
    let action = &peer.prompts[0]["request"]["action"];
    assert_eq!(action["kind"], "autoPrompt");
    assert_eq!(action["parts"][0]["text"], "go");
    if case == Scenario::LateFocus {
        assert_eq!(calls.focus, [FIRST, FIRST, SECOND]);
    } else {
        assert_eq!(calls.focus, [FIRST, SECOND]);
    }
}

// Reproduce a navigation already in flight independently of the
// provisional-tab fix. The peer must see focus before Home takes over.
fn retry_during_focus(tui: &Tui, client: &Arc<SwitchboardTransport>, observed: &Mutex<TabCalls>) {
    let (sent, received) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    observed.lock().unwrap().hold_focus = Some((sent, wait));
    let navigation = client.begin_focus_navigation(FIRST);
    let focus = client.clone();
    tui.app.spawn(
        async move { focus.open_session_with_navigation(FIRST, navigation).await },
        move |_, accepted| assert!(!accepted, "neighbour focus replaced Home"),
    );
    let back = client.clone();
    let window = tui.weak();
    tui.app.spawn(received, move |cx, result| {
        result.unwrap();
        back.show_home();
        assert!(!back.home_is_current());
        let ui = window.upgrade().unwrap();
        for _ in 0..2 {
            cx.app()
                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
            assert_eq!(editor_state(&ui).unwrap().0, "go");
        }
        resume.send(()).unwrap();
    });
}

#[test]
fn window_closes_before_the_unknown_reply() {
    exercise_retry(Scenario::WindowFirst);
}
#[test]
fn unknown_reply_before_window_closes() {
    exercise_retry(Scenario::ReplyFirst);
}
#[test]
fn refusal_does_not_focus_the_neighbour() {
    exercise_retry(Scenario::Refusal);
}
#[test]
fn late_neighbour_answer_releases_the_retry_once() {
    exercise_retry(Scenario::LateFocus);
}
