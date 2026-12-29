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

#[test]
fn live_query_and_filter_cycle_at_phone_and_desktop_width() {
    use super::super::dialog_input::{shell_width, type_text};
    for width in [48, 120] {
        shell_width(
            home_enter::peer(Order::Picker(12)),
            Route::Home,
            width,
            move |ui, _, _, _| {
                let owner = ui.weak();
                let mut phase = 0;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = owner.upgrade().unwrap();
                    let text = frame.text();
                    if !ui.dialogs.is_open() {
                        return;
                    }
                    let key = match phase {
                        0 if text.contains("Notebook 0") => {
                            assert_eq!(frame.row(0).find("Sessions"), Some(1), "{text}");
                            assert!(frame.row(0).trim_end().ends_with("esc"), "{text}");
                            assert!(frame.row(1).contains("Search sessions…"), "{text}");
                            assert!(frame.row(2).contains("Waiting"), "{text}");
                            assert!(frame.row(3).trim().is_empty(), "{text}");
                            assert!(frame.row(4).contains("Notebook 0"), "{text}");
                            phase = 1;
                            cx.app().defer(|cx| type_text(cx.app(), "BOOK 11"));
                            return;
                        }
                        1 if text.contains("Notebook 11") && !text.contains("Notebook 0") => "tab",
                        2 | 3 if text.contains("No matching sessions") => "tab",
                        4 if text.contains("Notebook 11") => {
                            assert!(text.contains("BOOK 11"), "{text}");
                            cx.quit();
                            return;
                        }
                        _ => return,
                    };
                    phase += 1;
                    cx.app().defer(move |cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
                    });
                });
            },
        );
    }
}
