use super::*;
#[path = "project_choice_test.rs"]
pub(super) mod project_choice;

pub(super) fn list(order: Order, endpoint: Value) -> Value {
    let count = match order {
        Order::Picker(count) => count,
        Order::Projects(_) => 1,
        _ => panic!("expected picker"),
    };
    let rows = (0..count)
        .map(|i| {
            let id = if i == 0 {
                FIRST.to_string()
            } else {
                format!("ses_extra{i}")
            };
            json!({"sessionId":id,"machineId":WORKSPACE,"workspaceId":WORKSPACE,
            "title":format!("Notebook {i}"),"endpoint":endpoint})
        })
        .collect::<Vec<_>>();
    json!({"sessions":rows})
}
fn mounted_picker(count: usize, chat: bool) {
    let order = Order::Picker(count.max(1));
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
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

    let route = if chat {
        assert!(runtime.block_on(transport.open_session(FIRST)));
        Route::Session { id: FIRST.into() }
    } else {
        Route::Home
    };
    if count == 0 {
        calls.lock().unwrap().home.as_mut().unwrap().order = Order::Picker(0);
        assert!(runtime.block_on(transport.refresh_sessions()));
    }
    let report = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let checked = Rc::new(Cell::new(0));
    let done = checked.clone();
    app.set_timeout(super::super::WATCHDOG, move |cx| {
        eprintln!("{}", cx.app().capture().unwrap().text());
        cx.quit();
    });
    run_with_adapter(
        &app,
        transport.clone(),
        clock,
        route,
        report,
        transport,
        move |ui| {
            let weak = ui.weak();
            let mut startup = !chat;
            let mut waiting = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                if startup || waiting {
                    if !ui.dialogs.is_open() {
                        return;
                    }
                    assert_eq!(
                        ui.dialogs.key().as_deref(),
                        Some("switchboard.agstui/switchboard.sessions"),
                        "{screen}"
                    );
                    if !screen.contains(if count == 0 {
                        "No sessions"
                    } else {
                        "Notebook 0"
                    }) {
                        return;
                    }
                    if waiting {
                        check_registry(&ui);
                        assert!(
                            ui.plugins
                                .entries()
                                .iter()
                                .any(|entry| entry.id == agstui_switchboard_plugin::PLUGIN_ID
                                    && entry.status == opencode_plugin::Status::Active)
                        );
                        done.set(done.get() + 1);
                    }
                    startup = false;
                    waiting = false;
                    cx.app().defer(move |_| ui.dialogs.clear());
                    return;
                }
                if ui.dialogs.is_open() || ui.textarea.borrow().is_none() {
                    return;
                }
                check_registry(&ui);
                let Some(word) = ["sessions", "session", "resume", "continue"].get(done.get())
                else {
                    cx.quit();
                    return;
                };
                waiting = true;
                cx.app().defer(move |cx| {
                    for ch in format!("/{word}").chars() {
                        cx.app().dispatch(Event::Key(
                            KeyEvent::from_shortcut(&ch.to_string()).unwrap(),
                        ));
                    }
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                });
            });
        },
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    assert_eq!(checked.get(), 4, "count={count} chat={chat}");
}
#[test]
fn typed_picker_on_home() {
    for count in [0, 1, 108] {
        mounted_picker(count, false);
    }
}
#[test]
fn typed_picker_in_chat() {
    for count in [0, 1, 108] {
        mounted_picker(count, true);
    }
}

fn check_registry(ui: &opencode_tui::Tui) {
    use crate::command_access::capability;
    use opentui::keymap::{CommandQuery, Visibility};
    let views = ui.keymap.commands();
    for cmd in ui
        .keymap
        .keymap()
        .commands(&CommandQuery::visibility(Visibility::Registered))
    {
        let Some(data) = cmd.data_as::<opencode_tui_ui::keymap::TuiCommand>() else {
            continue;
        };
        assert!(capability(&cmd.name).is_some(), "undeclared {}", cmd.name);
        if let Some(word) = &data.slash
            && capability(&cmd.name).is_some_and(|cap| {
                matches!(
                    cap.declaration(),
                    agstui_opencode_transport::Answer::Served(_)
                )
            })
            && let Some(view) = views.iter().find(|v| v.id == cmd.name && v.enabled)
        {
            assert!(
                views
                    .iter()
                    .filter_map(|v| v.slash.as_ref())
                    .any(|s| s.name == word.name || s.aliases.contains(&word.name)),
                "missing served {}",
                view.id
            );
        }
        if let Some(cap) = capability(&cmd.name)
            && matches!(
                cap.declaration(),
                agstui_opencode_transport::Answer::NotServed(_)
            )
        {
            assert!(
                !views
                    .iter()
                    .any(|view| view.id == cmd.name && (view.palette || view.slash.is_some())),
                "leaked {}",
                cmd.name
            );
        }
    }
    for v in &views {
        if let Some(s) = &v.slash {
            eprintln!("VISIBLE {} /{} {:?}", v.id, s.name, s.aliases);
        }
    }
}
