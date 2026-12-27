//! Real command lists, holds and replay against the delayed adapter.
use super::*;
use opencode_tui::Tui;
use opentui::keymap::{CommandQuery, Visibility};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Inventory,
    New,
    Clear,
    PaletteNew,
    PaletteClear,
    Replace,
    Edit,
    Escape,
    SessionEscape,
    Folder,
    Workspace,
    Mac,
}

// Active contains the host declarations even when a desktop layer hides them.
// Registered plugin-only additions need no exception. The shell intentionally
// disables built-in /btw (Switchboard supplies it) and the stock Home footer
// before mount. No mounted host command may disappear.
fn check_commands(ui: &Tui) {
    let engine = ui.keymap.keymap();
    let active = engine.commands(&CommandQuery::visibility(Visibility::Active));
    let visible = engine.commands(&CommandQuery::default());
    let views = ui.keymap.commands();
    let mut missing = Vec::new();
    let overrides = [
        "model.list",
        "agent.list",
        "variant.list",
        "session.new",
        "session.clear",
        "session.copy.id",
        "prompt.submit",
        "prompt.queue",
        "prompt.skills",
        "variant.cycle",
        "session.undo",
    ];
    for host in active.iter().filter(|cmd| cmd.data.is_some()) {
        let Some(current) = visible.iter().find(|cmd| cmd.name == host.name) else {
            panic!("missing {}", host.name)
        };
        if current.data.is_none()
            // Plugin Bind::command adds a second, untitled dispatch hook.
            // Compare the titled host declaration, including its slash data.
            || (host.title.is_some() && overrides.contains(&host.name.as_str())
                && !Rc::ptr_eq(host.data.as_ref().unwrap(), current.data.as_ref().unwrap()))
        {
            missing.push(host.name.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "lost host declarations (including palette/slash): {missing:?}"
    );
    for (id, title, slash) in [
        ("session.new", "New session", Some("new")),
        ("session.clear", "Clear session", Some("clear")),
        ("session.copy.id", "Copy session ID", None),
        ("session.undo", "Undo previous message", Some("undo")),
    ] {
        let entry = views.iter().find(|entry| entry.id == id).unwrap();
        assert!(entry.palette, "{id}");
        assert_eq!(entry.title.as_deref(), Some(title));
        assert_eq!(entry.group.as_deref(), Some("Session"));
        assert_eq!(entry.slash.as_ref().map(|s| s.name.as_str()), slash);
    }
    for (id, slash) in [
        ("model.list", "models"),
        ("agent.list", "agents"),
        ("variant.list", "variants"),
        ("prompt.skills", "skills"),
    ] {
        let entry = views.iter().find(|view| view.id == id).unwrap();
        assert_eq!(entry.slash.as_ref().unwrap().name, slash);
        if id != "variant.list" {
            assert!(entry.palette);
        }
    }
    assert!(ui.keymap.shortcut("session.new").is_some());
}

fn run(case: Case) {
    let narrow = case == Case::SessionEscape;
    let app = App::headless(opentui::app::HeadlessOptions {
        width: if narrow { 48 } else { 120 },
        height: 36,
        ..Default::default()
    })
    .unwrap();
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order: match case {
                Case::Mac => Order::OtherMac,
                Case::Workspace => Order::OtherWorkspace,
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
        Case::New | Case::Clear | Case::PaletteNew | Case::PaletteClear
    );
    let session = narrow || case == Case::Inventory;
    let (release, released) = watch::channel(if commands { BOTH } else { 0 });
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
    let mounted = move |tui: &Rc<Tui>| {
        let window = tui.weak();
        let mut phase = 0;
        let changed = Rc::new(Cell::new(false));
        let settled = Rc::new(Cell::new(false));
        let waiting = if narrow {
            "Waiting for this Mac …"
        } else {
            "Waiting for this Mac. Your prompt goes out then."
        };
        tui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            let home = matches!(&*ui.route(), Route::Home);
            let keys: &[&str] = match phase {
                0 if screen.contains("Transcript ses_one") && commands => {
                    phase = 1;
                    cx.app().defer(move |_| ui.show_session(SECOND.into()));
                    return;
                }
                1 if commands
                    && screen.contains("Transcript ses_two")
                    && ui.local.catalog_ready() =>
                {
                    assert!(ui.tabs.tabs(&ui).iter().any(|tab| tab.session_id == FIRST));
                    phase = 3;
                    match case {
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
                4 if commands && home => {
                    let tabs = ui.tabs.tabs(&ui);
                    assert!(tabs.iter().any(|tab| tab.session_id == FIRST));
                    assert_eq!(
                        tabs.iter().any(|tab| tab.session_id == SECOND),
                        matches!(case, Case::New | Case::PaletteNew)
                    );
                    &[]
                }
                0 if screen.contains("Transcript ses_one") && !session => &["ctrl+x", "n"],
                0 if session && arrived.get() == BOTH && screen.contains("Transcript ses_one") => {
                    phase = 1;
                    &["g", "o", "enter"]
                }
                1 if home && arrived.get() == BOTH => &["g", "o", "enter"],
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
                    match case {
                        Case::Replace => &["x", "enter"],
                        Case::Edit => &["x"],
                        Case::Folder | Case::Mac | Case::Workspace => {
                            let switched = changed.clone();
                            phase = 3;
                            let source = folder_client.clone();
                            ui.app.spawn(
                                async move {
                                    if case == Case::Mac {
                                        assert!(source.open_session(SECOND).await);
                                        source.show_home();
                                        return;
                                    }
                                    let workspace = if case == Case::Workspace {
                                        OTHER
                                    } else {
                                        WORKSPACE
                                    };
                                    let folder = if case == Case::Workspace {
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
                ) && !screen.contains("Waiting for ") =>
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
                4 if settled.get() => {
                    assert_eq!(
                        editor_state(&ui).unwrap().0,
                        if case == Case::Edit { "gox" } else { "go" }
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
        tui.app.set_timeout(super::super::WATCHDOG, |cx| cx.quit());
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
