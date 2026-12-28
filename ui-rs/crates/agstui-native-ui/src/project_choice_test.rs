use super::super::*;

pub(in super::super) fn start_options(order: Order, agents: Vec<Value>) -> Value {
    let Order::Projects(count) = order else {
        return json!({"agents":agents,"folders":["/demo"],"foldersTruncated":false});
    };
    let folders: Vec<_> = (0..count)
        .map(|i| {
            if i + 1 == count {
                "/notebooks".to_owned()
            } else {
                format!("/work/{i}")
            }
        })
        .collect();
    json!({"agents":agents,"folders":folders,"foldersTruncated":count==60})
}

#[test]
fn project_choice_reaches_next_start() {
    exercise(120, 60, "projects", false);
}
#[test]
fn project_choice_by_tap() {
    exercise(38, 1, "project", true);
}
#[test]
fn project_choice_empty_list() {
    exercise(38, 0, "open", false);
    exercise(120, 0, "projects", false);
}

#[test]
fn project_choice_wide_tap_and_narrow_enter() {
    exercise(120, 1, "open", true);
    exercise(38, 60, "projects", false);
}

#[test]
fn projects_survive_home_remount() {
    exercise_with_remount(120, 60, "projects", false, true);
}
fn exercise(width: u16, count: usize, word: &'static str, tap: bool) {
    exercise_with_remount(width, count, word, tap, false);
}
fn exercise_with_remount(width: u16, count: usize, word: &'static str, tap: bool, remount: bool) {
    let order = Order::Picker(1);
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order,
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
        .unwrap()
        .with_attachment_digest(opencode_util::hash::sha256_hex),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    assert!(runtime.block_on(transport.refresh_sessions()));

    let report = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let peer = calls.clone();
    let completed = Rc::new(Cell::new(false));
    let seen = completed.clone();
    let source = transport.clone();
    app.set_timeout(super::super::super::WATCHDOG, move |cx| {
        eprintln!("{}", cx.app().capture().unwrap().text());
        cx.quit();
    });
    run_with_adapter(
        &app,
        transport.clone(),
        clock,
        Route::Home,
        report,
        transport,
        move |ui| {
            let weak = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                let keys = match phase {
                    0 if screen.contains("Notebook 0") && ui.dialogs.is_open() => "escape",
                    1 if !ui.dialogs.is_open() && ui.local.catalog_ready() => {
                        eprintln!("Home: {screen}");
                        peer.lock().unwrap().home.as_mut().unwrap().order = Order::Projects(count);
                        if tap { "palette" } else { word }
                    }
                    2 if tap && screen.contains("Open session") => "menu",
                    2 if tap && width == 38 && screen.contains("Open sessio Session · ctrl+o") => {
                        assert!(
                            ui.keymap
                                .commands()
                                .iter()
                                .any(|entry| entry.id == "open.menu"
                                    && entry.title.as_deref() == Some("Open session or project"))
                        );
                        "narrow menu"
                    }
                    2 if ui.dialogs.key().as_deref() == Some("open")
                        && ui.data.read(|store| store.projects().len()) == count =>
                    {
                        if count == 0 {
                            assert!(!screen.contains("● demo"), "{screen}");
                            seen.set(true);
                            cx.quit();
                            return;
                        }
                        if count == 60 {
                            assert!(screen.contains("Only some"), "{screen}");
                            assert!(
                                ui.toasts.current().is_some_and(|toast| toast
                                    .message
                                    .contains("Only some folders")),
                                "{screen}"
                            );
                        }
                        "notebooks"
                    }
                    3 if screen.contains("notebooks") && ui.dialogs.is_open() => {
                        eprintln!("filtered: {screen}");
                        if tap { "tap" } else { "enter" }
                    }
                    4 if !ui.dialogs.is_open() => {
                        eprintln!(
                            "home_target={} selection={:?}",
                            opencode_tui::features::location::home_target(&ui).directory,
                            source.start_folder()
                        );
                        assert_eq!(source.start_folder().as_deref(), Some("/notebooks"));
                        assert_eq!(
                            opencode_tui::features::location::home_target(&ui).directory,
                            "/notebooks"
                        );
                        "go"
                    }
                    5 if !peer
                        .lock()
                        .unwrap()
                        .home
                        .as_ref()
                        .unwrap()
                        .creates
                        .is_empty() =>
                    {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                if !matches!(keys, "menu" | "narrow menu") {
                    phase += 1;
                }
                cx.app().defer(move |cx| {
                    let press = |key: &str| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    };
                    match keys {
                        "palette" => {
                            press("ctrl+p");
                            for ch in "project".chars() {
                                press(&ch.to_string());
                            }
                        }
                        "narrow menu" => crate::shell_schedule::tap_word(cx.app(), "Open sessio"),
                        "menu" => crate::shell_schedule::tap_word(cx.app(), "Open session"),
                        "tap" => crate::shell_schedule::tap_word(cx.app(), "notebooks"),
                        "escape" | "enter" => press(keys),
                        text => {
                            if text == word {
                                press("/");
                            }
                            for ch in text.chars() {
                                press(&ch.to_string())
                            }
                            if text != "notebooks" {
                                press("enter");
                                if remount && text == word {
                                    ui.navigate(Route::Home);
                                }
                            }
                        }
                    }
                });
            });
        },
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    assert!(completed.get(), "project dialog did not complete");
    let calls = calls.lock().unwrap();
    let starts = &calls.home.as_ref().unwrap().creates;
    if count == 0 {
        assert!(starts.is_empty());
        return;
    }
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["workingDirectory"], "/notebooks");
}
