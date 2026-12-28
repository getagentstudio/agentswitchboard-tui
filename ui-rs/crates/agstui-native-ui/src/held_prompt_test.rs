//! Real command lists, holds and replay against the delayed adapter.
use super::*;
use opencode_tui::Tui;
#[path = "host_commands_test.rs"]
mod host_commands;
use host_commands::check_commands;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Inventory,
    Deadline,
    New,
    Clear,
    PaletteNew,
    PaletteClear,
    Replace,
    Edit,
    Escape,
    SessionEscape,
    Escape48,
    Escape80,
    HomeDialog,
    SessionDialog,
    Picker,
    LostRelay,
    ChangeOnly,
    MacOnly,
    WorkspaceOnly,
    LateAgent,
    MissingAgent,
    Folder,
    Workspace,
    Mac,
}

fn run(case: Case) {
    let narrow = matches!(case, Case::Escape48 | Case::SessionEscape);
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width: if narrow {
            48
        } else if case == Case::Escape80 {
            80
        } else {
            120
        },
        height: if narrow {
            24
        } else if case == Case::Escape80 {
            30
        } else {
            36
        },
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order: match case {
                Case::LateAgent => Order::CarryAgent,
                Case::MissingAgent
                | Case::New
                | Case::Clear
                | Case::PaletteNew
                | Case::PaletteClear => Order::MissingAgent,
                Case::Mac | Case::MacOnly => Order::OtherMac,
                Case::Workspace | Case::WorkspaceOnly => Order::OtherWorkspace,
                _ => Order::Late,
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
    let commands = matches!(
        case,
        Case::New
            | Case::Clear
            | Case::PaletteNew
            | Case::PaletteClear
            | Case::LateAgent
            | Case::MissingAgent
    );
    let session = case == Case::SessionEscape
        || matches!(case, Case::Inventory | Case::SessionDialog | Case::Picker);
    let (release, released) = watch::channel(0);
    let adapter = Arc::new(DelayedLists {
        home: !session,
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
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let folder_client = transport.clone();
    let timer = clock.clone();
    let mounted = move |tui: &Rc<Tui>| {
        let window = tui.weak();
        let mut phase = 0;
        let changed = Rc::new(Cell::new(false));
        let settled = Rc::new(Cell::new(false));
        let waiting = if narrow {
            "Waiting for another Mac …"
        } else {
            "Waiting for another Mac. Your prompt goes out then."
        };
        tui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            let home = matches!(&*ui.route(), Route::Home);
            if commands && phase >= 4 {
                assert!(
                    ui.toasts.current().is_none(),
                    "{case:?} showed {:?}",
                    ui.toasts.current().map(|n| n.message)
                );
            }
            let keys: &[&str] = match phase {
                0 if screen.contains("Transcript ses_one") && commands => {
                    phase = 1;
                    cx.app().defer(move |_| ui.show_session(SECOND.into()));
                    return;
                }
                1 if commands
                    && screen.contains("Transcript ses_two")
                    && ui.local.catalog_ready()
                    && screen.contains("Claude · Plan") =>
                {
                    assert!(ui.tabs.tabs(&ui).iter().any(|tab| tab.session_id == FIRST));
                    phase = 3;
                    match case {
                        Case::LateAgent | Case::MissingAgent => &["ctrl+x", "n"],
                        Case::New => &["/", "n", "e", "w", "enter"],
                        Case::Clear => &["/", "c", "l", "e", "a", "r", "enter"],
                        Case::PaletteNew => &[
                            "ctrl+p", "n", "e", "w", "space", "s", "e", "s", "s", "i", "o", "n",
                            "enter",
                        ],
                        _ => &[
                            "ctrl+p", "c", "l", "e", "a", "r", "space", "s", "e", "s", "s", "i",
                            "o", "n", "enter",
                        ],
                    }
                }
                4 if commands && home && arrived.get() == BOTH => {
                    phase = 5;
                    release.send_replace(BOTH);
                    return;
                }
                5 if commands
                    && home
                    && ui
                        .local
                        .models(|ms| ms.iter().any(|model| model.id == "default"))
                    && screen.contains(if case == Case::LateAgent {
                        "Claude · Plan"
                    } else {
                        "Claude · Auto"
                    }) =>
                {
                    let tabs = ui.tabs.tabs(&ui);
                    assert!(tabs.iter().any(|tab| tab.session_id == FIRST));
                    assert_eq!(
                        tabs.iter().any(|tab| tab.session_id == SECOND),
                        matches!(
                            case,
                            Case::New | Case::PaletteNew | Case::LateAgent | Case::MissingAgent
                        )
                    );
                    &[]
                }
                0 if screen.contains("Transcript ses_one") && !session => &["ctrl+x", "n"],
                0 if session && arrived.get() == BOTH && screen.contains("Transcript ses_one") => {
                    phase = 1;
                    &["g", "o", "enter"]
                }
                1 if home && arrived.get() == BOTH => &["g", "o", "enter"],
                2 if case == Case::Deadline => {
                    assert!(screen.contains(waiting));
                    timer.advance(std::time::Duration::from_secs(15));
                    phase = 3;
                    return;
                }
                3 if case == Case::Deadline && screen.contains("didn't answer") => {
                    assert_eq!(editor_state(&ui).unwrap().0, "go");
                    assert!(!screen.contains("Waiting for "));
                    &[]
                }
                3 if case == Case::Deadline => return,
                2 if case == Case::Inventory => {
                    check_commands(&ui);
                    &[]
                }
                2 if matches!(
                    case,
                    Case::Replace | Case::Folder | Case::Mac | Case::Workspace
                ) || screen.contains(waiting) =>
                {
                    assert_eq!(editor_state(&ui).unwrap().0, "go");
                    if matches!(case, Case::Escape | Case::Escape48 | Case::Escape80) {
                        let cells = frame
                            .cells
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| {
                                !c.symbol.trim().is_empty() || c.bg != frame.cells[0].bg
                            })
                            .map(|(i, c)| {
                                json!([i, c.symbol, c.fg.r, c.fg.g, c.fg.b, c.bg.r, c.bg.g, c.bg.b])
                            })
                            .collect::<Vec<_>>();
                        println!("wait-frame {}", json!([frame.width, frame.height, cells]));
                    }
                    match case {
                        Case::HomeDialog | Case::SessionDialog => &["ctrl+p"],
                        Case::Picker => {
                            phase = 3;
                            cx.app().defer(move |_| {
                                ui.keymap.dispatch("model.list", None);
                            });
                            return;
                        }
                        Case::LostRelay => {
                            phase = 3;
                            folder_client.relay_closed();
                            return;
                        }
                        Case::Replace => &["x", "enter"],
                        Case::Edit => &["backspace"],
                        Case::ChangeOnly
                        | Case::MacOnly
                        | Case::WorkspaceOnly
                        | Case::Folder
                        | Case::Mac
                        | Case::Workspace => {
                            let switched = changed.clone();
                            phase = 3;
                            let source = folder_client.clone();
                            ui.app.spawn(
                                async move {
                                    if matches!(case, Case::Mac | Case::MacOnly) {
                                        assert!(source.open_session(SECOND).await);
                                        source.show_home();
                                        return;
                                    }
                                    let workspace =
                                        if matches!(case, Case::Workspace | Case::WorkspaceOnly) {
                                            OTHER
                                        } else {
                                            WORKSPACE
                                        };
                                    let folder =
                                        if matches!(case, Case::Workspace | Case::WorkspaceOnly) {
                                            "/demo"
                                        } else {
                                            "/other"
                                        };
                                    let request = Request {
                                        method: "POST",
                                        url: Url::parse(
                                            "http://switchboard.invalid/api/switchboard/folder",
                                        )
                                        .unwrap(),
                                        body: Some(
                                            serde_json::to_vec(
                                                &json!({"workspace":workspace,"folder":folder}),
                                            )
                                            .unwrap()
                                            .into(),
                                        ),
                                        headers: vec![],
                                    };
                                    assert_eq!(source.send(request).await.unwrap().status, 200);
                                },
                                move |cx, ()| {
                                    switched.set(true);
                                    if matches!(
                                        case,
                                        Case::ChangeOnly | Case::WorkspaceOnly | Case::MacOnly
                                    ) {
                                        cx.app().request_redraw();
                                        return;
                                    }
                                    cx.app().dispatch(Event::Key(
                                        KeyEvent::from_shortcut("enter").unwrap(),
                                    ))
                                },
                            );
                            return;
                        }
                        _ => &["escape"],
                    }
                }
                3 if case == Case::LostRelay
                    && screen.contains("Not connected. Your text is still here.") =>
                {
                    assert!(!screen.contains("Waiting for "));
                    assert_eq!(editor_state(&ui).unwrap().0, "go");
                    &[]
                }
                3 if case == Case::LostRelay => return,
                3 if matches!(case, Case::HomeDialog | Case::SessionDialog)
                    && ui.dialogs.is_open() =>
                {
                    assert!(
                        !screen.contains("Waiting for "),
                        "dialog still has a hold behind it"
                    );
                    phase = 5;
                    &["escape"]
                }
                6 if matches!(case, Case::HomeDialog | Case::SessionDialog) => {
                    assert!(!ui.dialogs.is_open(), "one Escape must close the dialog");
                    if case == Case::SessionDialog {
                        assert!(ui.toasts.current().is_none());
                    }
                    phase = 3;
                    cx.app().request_redraw();
                    return;
                }
                3 if matches!(case, Case::ChangeOnly | Case::MacOnly | Case::WorkspaceOnly)
                    && !changed.get() =>
                {
                    return;
                }
                3 if matches!(case, Case::Mac | Case::Workspace | Case::Folder)
                    && !changed.get() =>
                {
                    return;
                }
                3 if case == Case::Mac
                    && !screen.contains("Waiting for Studio. Your prompt goes out then.") =>
                {
                    return;
                }
                3 if matches!(
                    case,
                    Case::Replace | Case::Folder | Case::Mac | Case::Workspace
                ) =>
                {
                    phase = 4;
                    release.send_replace(BOTH);
                    return;
                }
                3 if !matches!(
                    case,
                    Case::Replace | Case::Folder | Case::Mac | Case::Workspace
                ) && (case == Case::Edit || !screen.contains("Waiting for ")) =>
                {
                    let at = opencode_tui::features::location::active(&ui);
                    let tasks = opencode_tui::prompt::metadata::sync(&ui.data, &at);
                    phase = 4;
                    release.send_replace(BOTH);
                    let ready = settled.clone();
                    ui.app.spawn(
                        async move {
                            for task in tasks {
                                let _ = task.await;
                            }
                        },
                        move |cx, ()| {
                            ready.set(true);
                            cx.app().request_redraw();
                        },
                    );
                    return;
                }
                4 if settled.get() && !screen.contains("Waiting for ") => {
                    let notice = ui.toasts.current().map(|n| n.message);
                    match case {
                        Case::SessionEscape | Case::SessionDialog | Case::Picker => {
                            assert_eq!(notice, None)
                        }
                        Case::Edit => assert_eq!(
                            notice.as_deref(),
                            Some("Not sent: the text changed. Press Enter again.")
                        ),
                        Case::ChangeOnly | Case::MacOnly | Case::WorkspaceOnly => assert_eq!(
                            notice.as_deref(),
                            Some("The destination changed. Choose again.")
                        ),
                        _ => assert!(
                            notice.is_some_and(|text| text.starts_with("Not sent")),
                            "{case:?}"
                        ),
                    }
                    assert_eq!(
                        editor_state(&ui).unwrap().0,
                        if case == Case::Edit { "g" } else { "go" }
                    );
                    assert!(!screen.contains("Waiting for "));
                    &[]
                }
                4 if !commands && screen.contains("Transcript ses_two") => {
                    assert!(!screen.contains("Waiting for "));
                    &[]
                }
                _ => return,
            };
            if keys.is_empty() {
                done.set(true);
                cx.quit();
                return;
            }
            phase += 1;
            cx.app().defer(move |cx| {
                for key in keys {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                }
            });
        });
        tui.app.set_timeout(super::super::WATCHDOG, move |cx| {
            if let Ok(frame) = cx.app().capture() {
                eprintln!("{case:?}: {}", frame.text());
            }
            cx.quit();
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
    let calls = calls.lock().unwrap();
    let peer = calls.home.as_ref().unwrap();
    assert!(
        finished.get(),
        "{case:?}: {} creates and {} prompts",
        peer.creates.len(),
        peer.prompts.len()
    );
    let sends = usize::from(matches!(
        case,
        Case::Replace | Case::Folder | Case::Mac | Case::Workspace
    ));
    assert_eq!(peer.creates.len(), sends);
    assert_eq!(peer.prompts.len(), sends);
    if sends == 1 {
        assert_eq!(
            peer.creates[0]["targetMachineId"],
            if case == Case::Mac { OTHER } else { WORKSPACE }
        );
        assert_eq!(
            peer.creates[0]["workspaceId"],
            if case == Case::Workspace {
                OTHER
            } else {
                WORKSPACE
            }
        );
        assert_eq!(
            peer.creates[0]["workingDirectory"],
            if case == Case::Folder {
                "/other"
            } else {
                "/demo"
            }
        );
        assert_eq!(
            peer.prompts[0]["request"]["action"]["parts"][0]["text"],
            if case == Case::Replace { "gox" } else { "go" }
        );
    }
}
#[test]
fn inventory() {
    run(Case::Inventory);
}
#[test]
fn new() {
    run(Case::New);
}
#[test]
fn clear() {
    run(Case::Clear);
}
#[test]
fn palette_new() {
    run(Case::PaletteNew);
}
#[test]
fn palette_clear() {
    run(Case::PaletteClear);
}
#[test]
fn replace() {
    run(Case::Replace);
}
#[test]
fn edit() {
    run(Case::Edit);
}
#[test]
fn escape() {
    run(Case::Escape);
}
#[test]
fn session_escape() {
    run(Case::SessionEscape);
}
#[test]
fn folder() {
    run(Case::Folder);
}
#[test]
fn changed_mac_replaces_the_first_destination() {
    run(Case::Mac);
}
#[test]
fn changed_workspace_replaces_the_first_destination() {
    run(Case::Workspace);
}
#[test]
fn dialog_cancels_home_hold() {
    run(Case::HomeDialog);
}
#[test]
fn dialog_cancels_session_hold() {
    run(Case::SessionDialog);
}
#[test]
fn queued_picker_ends_the_hold() {
    run(Case::Picker);
}
#[test]
fn relay_loss_explains_the_held_enter_before_any_list_reply() {
    run(Case::LostRelay);
}
#[test]
fn changed_folder_without_enter_explains_refusal() {
    run(Case::ChangeOnly);
}
#[test]
fn late_agent_is_carried_when_listed() {
    run(Case::LateAgent);
}
#[test]
fn absent_agent_uses_home_default() {
    run(Case::MissingAgent);
}

#[test]
fn escape_at_48_columns() {
    run(Case::Escape48);
}
#[test]
fn escape_at_80_columns() {
    run(Case::Escape80);
}

#[test]
fn changed_mac_without_enter_explains_refusal() {
    run(Case::MacOnly);
}
#[test]
fn changed_workspace_without_enter_explains_refusal() {
    run(Case::WorkspaceOnly);
}

#[test]
fn home_list_deadline() {
    run(Case::Deadline);
}
