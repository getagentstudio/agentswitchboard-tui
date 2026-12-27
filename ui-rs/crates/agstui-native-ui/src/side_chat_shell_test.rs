use super::{App, Arc, Cell, FIRST, Rc, Route, TabCalls, WATCHDOG, json, serve_tabs};

#[test]
fn fullscreen_side_chat_keeps_typing_across_a_live_main_event() {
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
            let key = |app: &App, name: &str| app.dispatch(Event::Key(KeyEvent::from_shortcut(name).unwrap()));
            match phase {
                0 if screen.contains("Transcript ses_one") => {
                    phase = 1;
                    let bindings: Vec<_> = tui.keymap.commands().into_iter()
                        .filter(|cmd| cmd.slash.as_ref().is_some_and(|slash| slash.name == "btw"))
                        .map(|cmd| cmd.id).collect();
                    assert_eq!(bindings, ["switchboard.btw"]);
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/btw");
                        key(cx.app(), "enter");
                    });
                }
                1 if screen.contains("Side chat") && screen.contains("[full]") => {
                    phase = 2;
                    cx.app().defer(move |cx| type_text(cx.app(), "concur"));
                }
                2 if screen.contains("concur") => {
                    phase = 3;
                    cx.app().defer(move |_| {
                        let event: adapter_api::generated::V2Event = serde_json::from_value(json!({
                            "id":"evt_live", "type":"session.inbox.enqueued", "created":20,
                            "durable":{"aggregateID":FIRST, "seq":10, "version":1},
                            "data":{"sessionID":FIRST, "inboxID":"main-live",
                                "item":{"type":"user", "delivery":"steer", "payload":{"text":"next main message"}}}
                        })).unwrap();
                        tui.data.apply([event]);
                    });
                }
                3 if tui.data.read(|s| s.message(&FIRST.into(), "main-live").is_some()) => {
                    phase = 4;
                    cx.app().defer(move |cx| type_text(cx.app(), "rency now"));
                }
                4 if screen.contains("concurrency now") => {
                    assert!(observed.lock().unwrap().actions.is_empty());
                    phase = 5;
                    cx.app().defer(move |cx| key(cx.app(), "enter"));
                }
                5 if screen.contains("First response") => {
                    phase = 6;
                    cx.app().defer(move |cx| key(cx.app(), "escape"));
                }
                6 if !screen.contains("Side chat") && screen.contains("next main message") => {
                    assert!(!screen.contains("First response"));
                    phase = 7;
                    cx.app().defer(move |cx| {
                        cx.app().resize(120, 36).unwrap();
                        key(cx.app(), "f8");
                    });
                }
                7 if screen.contains("[split]")
                     && screen.contains("First response")
                     && screen.contains("next main message") => {
                    phase = 8;
                    cx.app().defer(move |cx| key(cx.app(), "ctrl+n"));
                }
                8 if screen.contains("Ask about this session") && !screen.contains("First response") => {
                    phase = 9;
                    cx.app().defer(move |cx| key(cx.app(), "escape"));
                }
                9 if !screen.contains("Side chat") && screen.contains("next main message") => {
                    phase = 10;
                    cx.app().defer(move |cx| {
                        cx.app().resize(48, 24).unwrap();
                        type_text(cx.app(), "/btw quick question");
                        key(cx.app(), "enter");
                    });
                }
                10 if screen.contains("[full]")
                    && screen.contains("quick question")
                    && screen.contains("First response") => {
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
    assert_eq!(
        calls.lock().unwrap().actions,
        [
            json!({"kind":"sideChat","question":"concurrency now"}),
            json!({"kind":"closeSideChat","sideChatId":"thread"}),
            json!({"kind":"sideChat","question":"quick question"})
        ]
    );
}
