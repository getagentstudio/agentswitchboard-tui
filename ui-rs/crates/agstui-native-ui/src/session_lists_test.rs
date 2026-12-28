//! Separate the adapter's list replies after the session has been selected.
use super::*;
use opencode_tui::Tui;

#[derive(Copy, Clone, Debug)]
enum Send {
    Queue,
    Submit,
    Palette,
    Edit,
    Dialog,
    Tab,
}

fn delayed(initial: u8, send: Send) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order: Order::Late,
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
    let (release, released) = watch::channel(initial);
    let adapter = Arc::new(DelayedLists {
        home: false,
        client: transport.clone(),
        released,
        proxy: app.proxy(),
    });
    let arrived = Rc::new(Cell::new(0));
    let reads = arrived.clone();
    app.on_message(move |cx, msg: &Arrived| {
        reads.set(reads.get() | msg.0);
        cx.app().request_redraw();
    });
    let resume = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let checked = Rc::new(Cell::new(false));
    let witnessed = checked.clone();
    let observed = calls.clone();
    let mounted = move |tui: &Rc<Tui>| {
        let weak = tui.weak();
        let mut pressed = false;
        let settled = Rc::new(Cell::new(false));
        tui.app.on_headless_frame(move |cx, frame| {
            let ui = weak.upgrade().unwrap();
            let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            if pressed {
                if !observed
                    .lock()
                    .unwrap()
                    .home
                    .as_ref()
                    .unwrap()
                    .prompts
                    .is_empty()
                    || settled.get() && matches!(send, Send::Edit | Send::Dialog | Send::Tab)
                {
                    witnessed.set(true);
                    cx.quit();
                }
                return;
            }
            if !screen.contains("Transcript ses_one")
                || arrived.get() != BOTH
                || ui.dialogs.is_open()
            {
                return;
            }
            if initial == AGENTS && ui.local.agent().is_none()
                || initial == MODELS && !ui.local.catalog_ready()
            {
                return;
            }
            pressed = true;
            let release = release.clone();
            let finished = settled.clone();
            cx.app().defer(move |cx| {
                let key = |key: &str| {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
                };
                for k in ["g", "o"] {
                    key(k);
                }
                match send {
                    Send::Submit => {
                        ui.keymap.dispatch("prompt.submit", None);
                    }
                    Send::Palette => {
                        ui.keymap.dispatch("prompt.queue", None);
                    }
                    _ => {
                        key("ctrl+x");
                        key("enter");
                    }
                }
                assert_eq!(
                    editor_state(&ui).unwrap().0,
                    "go",
                    "submission escaped the hold"
                );
                let location = opencode_tui::features::location::active(&ui);
                let reads = opencode_tui::prompt::metadata::sync(&ui.data, &location);
                match send {
                    Send::Edit => key("x"),
                    Send::Dialog => key("ctrl+p"),
                    Send::Tab => ui.show_session(SECOND.into()),
                    _ => {}
                }
                release.send_replace(BOTH);
                ui.app.spawn(
                    async move {
                        for read in reads {
                            let _ = read.await;
                        }
                    },
                    move |cx, ()| {
                        finished.set(true);
                        cx.app().request_redraw();
                    },
                );
            });
        });
    };
    run_with_adapter(
        &app,
        transport,
        clock,
        Route::Session { id: FIRST.into() },
        resume,
        adapter,
        mounted,
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    assert!(
        checked.get(),
        "no completion after {send:?}, first list {initial}"
    );
    let calls = calls.lock().unwrap();
    let prompts = &calls.home.as_ref().unwrap().prompts;
    if matches!(send, Send::Edit | Send::Tab | Send::Dialog) {
        assert!(prompts.is_empty());
    } else {
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["target"]["sessionId"], FIRST);
        assert_eq!(
            prompts[0]["request"]["action"]["kind"],
            if matches!(send, Send::Submit) {
                "autoPrompt"
            } else {
                "queuePrompt"
            }
        );
        assert_eq!(prompts[0]["request"]["action"]["parts"][0]["text"], "go");
    }
}
#[test]
fn queue_before_models() {
    delayed(AGENTS, Send::Queue);
}
#[test]
fn queue_before_agents() {
    delayed(MODELS, Send::Queue);
}
#[test]
fn queue_command_before_both() {
    delayed(0, Send::Palette);
}
#[test]
fn submit_command_before_both() {
    delayed(0, Send::Submit);
}
#[test]
fn editing_cancels_the_queue() {
    delayed(0, Send::Edit);
}
#[test]
fn another_tab_cancels_the_queue() {
    delayed(0, Send::Tab);
}
#[test]
fn an_open_dialog_cancels_the_queue() {
    delayed(0, Send::Dialog);
}
