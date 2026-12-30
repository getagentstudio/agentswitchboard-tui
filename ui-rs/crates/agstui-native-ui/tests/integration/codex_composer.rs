//! Drive the actual editor on a Codex session with no Router connection.
use super::*;
use std::{cell::Cell, rc::Rc};

struct MissingLog {
    ending: &'static str,
    probes: usize,
}

impl relay_server::Script for MissingLog {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, _args: &Value) -> Option<Value> {
        match name {
            "session_list" => {
                let endpoint = endpoint();
                Some(
                    json!({"sessions":[{"sessionId":relay_server::SESSION,"machineId":"desktop","title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint}],
                "machines":[{"machineId":"desktop","thisMac":false,"reachable":true,"endpoints":[endpoint]}]}),
                )
            }
            "session_capabilities" => {
                self.probes += 1;
                Some(match self.ending {
                    "refused" => json!({"kind":"refused"}),
                    "unavailable" => json!({"kind":"unavailable","reason":"storeUnavailable"}),
                    _ => json!({"mcpResult":"error","kind":"notFound","message":"No log"}),
                })
            }
            "session_read_page" => {
                Some(json!({"mcpResult":"error","kind":"notFound","message":"No log"}))
            }
            "events_observe"
            | "session_command_submit"
            | "session_approvals_list"
            | "session_files_find"
            | "session_settings_change"
            | "session_attachment_begin" => panic!("attempted {name} without a log"),
            _ => None,
        }
    }
}

fn exercise(width: u16, height: u16, missing: Option<&'static str>) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width,
        height,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let mut scene = Scenario {
        catalog: Catalog::Codex,
        reads: 0,
        changed: false,
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        hold_reply: false,
    };
    let server = std::thread::spawn(move || {
        if let Some(ending) = missing {
            let mut peer = MissingLog { ending, probes: 0 };
            relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
            assert_eq!(peer.probes, 1);
        } else {
            relay_server::serve_ordered(relay, Arc::default(), false, None, Some(&mut scene), None);
        }
        scene.sent
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            session: Some(relay_server::SESSION.parse().unwrap()),
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let window = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                let reason =
                    "Codex chats can't be driven from this TUI yet. Open this chat in Codex.";
                assert!(
                    ![
                        "Connection lost",
                        "Trying again",
                        "declared error",
                        "session not admitted",
                        "The Mac didn't answer"
                    ]
                    .iter()
                    .any(|s| screen.contains(s)),
                    "{screen}"
                );
                if phase == 0 {
                    assert!(
                        screen.matches("Codex chats can't be driven").count() <= 1,
                        "{screen}"
                    );
                }
                let (state, keys) = match phase {
                    0 if missing.is_some()
                        && screen.contains("Codex chats can't be driven")
                        && screen.contains("Codex ·") =>
                    {
                        ("open", "/models")
                    }
                    0 if screen.contains("Native transcript")
                        && screen.contains("Codex · Auto")
                        && screen.contains("Codex chats can't be driven") =>
                    {
                        ("open", "/models")
                    }
                    1 if screen.contains("/models") && screen.contains("Switch model") => {
                        ("", "\n")
                    }
                    2 if ui.toasts.current().is_some_and(|n| n.message == reason)
                        && screen.contains("Codex chats") =>
                    {
                        ("models", "")
                    }
                    3 if ui.toasts.current().is_none() => ("", "keep this draft"),
                    4 if screen.contains("keep this draft") => ("", "\n"),
                    5 if screen.contains("keep this draft") => ("draft", "\x10queue prompt"),
                    6 if ui.dialogs.is_open() && screen.contains("queue prompt") => {
                        assert!(!screen.contains("Queue prompt"), "{screen}");
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                if !state.is_empty() {
                    let cells = frame
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, cell)| {
                            !cell.symbol.trim().is_empty() || cell.bg != frame.cells[0].bg
                        })
                        .map(|(i, cell)| {
                            json!([
                                i,
                                cell.symbol,
                                cell.fg.r,
                                cell.fg.g,
                                cell.fg.b,
                                cell.bg.r,
                                cell.bg.g,
                                cell.bg.b
                            ])
                        })
                        .collect::<Vec<_>>();
                    println!(
                        "codex-frame {}",
                        json!([state, frame.width, frame.height, cells])
                    );
                }
                if state == "draft" {
                    let strip = if width >= 80 {
                        reason
                    } else {
                        "Codex chats can't be driven from this TUI…"
                    };
                    assert!(screen.contains(strip), "{screen}");
                    assert!(!screen.contains("Queue prompt"));
                    ui.keymap.dispatch("prompt.queue", None);
                    assert_eq!(
                        ui.textarea.borrow().as_ref().unwrap().text(),
                        "keep this draft"
                    );
                }
                phase += 1;
                cx.app().defer(move |cx| {
                    if state == "models" {
                        ui.toasts.dismiss();
                    }
                    for c in keys.chars() {
                        let key = match c {
                            '\n' => "enter".to_owned(),
                            ' ' => "space".to_owned(),
                            '\x10' => "ctrl+p".to_owned(),
                            ch => ch.to_string(),
                        };
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(&key).unwrap()));
                    }
                    cx.app().request_redraw();
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    assert!(server.join().unwrap().is_empty());
    assert!(done.get(), "Codex composer at {width}x{height}");
}

#[test]
fn narrow_codex() {
    exercise(48, 24, None);
}
#[test]
fn standard_codex() {
    exercise(80, 24, None);
}
#[test]
fn wide_codex() {
    exercise(120, 36, None);
}

#[test]
fn missing_codex_log_at_each_width() {
    for (width, height, ending) in [
        (48, 24, "refused"),
        (80, 30, "refused"),
        (120, 36, "notFound"),
        (80, 24, "refused"),
    ] {
        exercise(width, height, Some(ending));
    }
}

#[test]
fn every_blocked_codex_action_explains_the_missing_log() {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = MissingLog {
            ending: "refused",
            probes: 0,
        };
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer.probes
    });
    let step = Rc::new(Cell::new(0));
    let completed = step.clone();
    let actions = [
        "agent.list",
        "variant.list",
        "session.compact",
        "session.fork",
        "switchboard.btw",
        "switchboard.approvals",
        "image",
        "pdf",
        "@",
    ];
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: Some(relay_server::SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let window = tui.weak();
            let mut waiting = false;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                if waiting {
                    let Some(notice) = ui.toasts.current() else {
                        return;
                    };
                    assert_eq!(
                        notice.message,
                        "Codex chats can't be driven from this TUI yet. Open this chat in Codex.",
                        "{screen}"
                    );
                    assert!(!ui.dialogs.is_open(), "{screen}");
                    println!("explained {}", actions[step.get()]);
                    step.set(step.get() + 1);
                    ui.toasts.dismiss();
                    waiting = false;
                    cx.app().request_redraw();
                    return;
                }
                if step.get() == actions.len() {
                    cx.quit();
                    return;
                }
                if !screen.contains("Codex chats can't be driven") || !screen.contains("Codex ·") {
                    return;
                }
                let action = actions[step.get()];
                waiting = true;
                cx.app().defer(move |cx| {
                    match action {
                        "@" => {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut(action).unwrap()));
                        }
                        "image" => {
                            cx.app()
                                .dispatch(Event::Paste("data:image/png;base64,YWJj".into()));
                        }
                        "pdf" => {
                            cx.app().dispatch(Event::Paste(
                                concat!(
                                    env!("CARGO_MANIFEST_DIR"),
                                    "/tests/fixtures/reader notes.pdf"
                                )
                                .into(),
                            ));
                        }
                        command => {
                            ui.keymap.dispatch(command, None);
                        }
                    }
                    cx.app().request_redraw();
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(server.join().unwrap(), 1);
    assert_eq!(completed.get(), actions.len());
}

#[test]
fn home_explains_codex_without_offering_a_start_and_preserves_submission_errors() {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let mut scene = Scenario {
        catalog: Catalog::Create,
        reads: 0,
        changed: false,
        created: false,
        sent: vec![],
        proxy: app.proxy(),
        hold_reply: false,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut scene))
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: Some(relay_server::SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let window = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                match phase {
                    0 if screen.contains("Native transcript")
                        && screen.contains("Claude · Code") =>
                    {
                        cx.app().defer(|cx| {
                            for key in ["/", "n", "e", "w", "enter"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    1 if matches!(&*ui.route(), opencode_tui::Route::Home)
                        && screen.contains("Claude · Auto") =>
                    {
                        cx.app().defer(move |_| {
                            ui.keymap.dispatch("agent.list", None);
                        });
                    }
                    2 if screen.contains("Search agents")
                        && screen.contains("Codex: start it in Codex for now") =>
                    {
                        assert!(
                            ui.local
                                .agents()
                                .iter()
                                .all(|a| !a.id.as_str().contains("Codex"))
                        );
                        println!("home agent note: {screen}");
                        cx.app().defer(move |_| {
                            ui.dialogs.clear();
                            ui.toasts.error("declared error 409");
                        });
                    }
                    3 if ui
                        .toasts
                        .current()
                        .is_some_and(|n| n.message == "declared error 409") =>
                    {
                        cx.app().defer(move |_| {
                            let mut notice = ui.toasts.current().unwrap();
                            notice.message = "The Mac is offline.".into();
                            ui.toasts.show(notice.title("Failed to send prompt"));
                        });
                    }
                    4 if ui.toasts.current().is_some_and(|n| {
                        n.title.as_deref() == Some("Not sent") && n.message == "The Mac is offline."
                    }) =>
                    {
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                }
                phase += 1;
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    server.join().unwrap();
    assert!(done.get());
}

// A capability failure can show the outage before the watch has even failed.
// Advance the shared clock only after the first follow retry has a deadline.
struct RetryScheduled;
struct FollowClock {
    clock: ManualLinkClock,
    proxy: AppProxy,
}
impl agentstudio_link_core::LinkClock for FollowClock {
    fn now(&self) -> agentstudio_link_core::LinkInstant {
        self.clock.now()
    }
    fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }
    fn sleep_until(
        &self,
        at: agentstudio_link_core::LinkInstant,
    ) -> agentstudio_link_core::LinkSleep {
        let sleep = self.clock.sleep_until(at);
        if at == self.now().after(Duration::from_secs(1)) {
            let _ = self.proxy.send(RetryScheduled);
        }
        sleep
    }
}

struct Retried;
struct Unavailable {
    base: MissingLog,
    watches: usize,
    proxy: AppProxy,
}
impl relay_server::Script for Unavailable {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "events_observe" | "session_read_page" => {
                if name == "events_observe" {
                    self.watches += 1;
                    if self.watches == 2 {
                        assert!(self.proxy.send(Retried).is_ok());
                    }
                }
                Some(json!({"mcpResult":"error","kind":"unavailable","message":"Unavailable"}))
            }
            "session_capabilities" if self.base.ending == "gateway" => {
                Some(json!({"mcpResult":"error","kind":"unavailable","message":"Unavailable"}))
            }
            _ => relay_server::Script::reply(&mut self.base, name, args),
        }
    }
}

#[test]
fn codex_outage_keeps_the_draft_and_retries_even_if_the_directory_said_reachable() {
    for ending in ["unavailable", "gateway"] {
        crate::shell_schedule::one_worker!();
        let app = App::headless(Default::default()).unwrap();
        crate::shell_schedule::schedule_ui(&app);
        let (ui, relay) = UnixStream::pair().unwrap();
        let proxy = app.proxy();
        let server = std::thread::spawn(move || {
            let mut peer = Unavailable {
                base: MissingLog { ending, probes: 0 },
                watches: 0,
                proxy,
            };
            relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
            peer.watches
        });
        let retried = Rc::new(Cell::new(false));
        let signal = retried.clone();
        app.on_message(move |cx, _: &Retried| {
            signal.set(true);
            cx.app().request_redraw();
        });
        let scheduled = Rc::new(Cell::new(false));
        let ready = scheduled.clone();
        app.on_message(move |cx, _: &RetryScheduled| {
            ready.set(true);
            cx.app().request_redraw();
        });
        let clock = Arc::new(FollowClock {
            clock: ManualLinkClock::new(),
            proxy: app.proxy(),
        });
        let done = Rc::new(Cell::new(false));
        let seen = done.clone();
        let result = run_with_stream(
            app,
            ui,
            CliOptions {
                session: Some(relay_server::SESSION.parse().unwrap()),
                machine: None,
                workspace: Some(WORKSPACE.parse().unwrap()),
            },
            clock.clone(),
            None,
            |tui| {
                let mut phase = 0;
                tui.app.on_headless_frame(move |cx, frame| {
                    let text = frame.text();
                    assert!(!text.contains("Open this chat in Codex."), "{text}");
                    match phase {
                        0 if text.contains("Coming back") && text.contains("Connection lost") => {
                            cx.app().defer(|cx| {
                                for key in ["d", "r", "a", "f", "t", "enter"] {
                                    cx.app().dispatch(Event::Key(
                                        KeyEvent::from_shortcut(key).unwrap(),
                                    ));
                                }
                            });
                        }
                        1 if scheduled.get()
                            && text.contains("draft")
                            && text.contains("Your text is still here") =>
                        {
                            clock.clock.advance(Duration::from_secs(1));
                        }
                        2 if retried.get()
                            && text.contains("draft")
                            && text.contains("Coming back") =>
                        {
                            println!("Codex outage {ending}: {text}");
                            seen.set(true);
                            cx.quit();
                        }
                        _ => return,
                    }
                    phase += 1;
                });
                let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                    eprintln!("{}", cx.app().capture().unwrap().text());
                    cx.quit();
                });
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(server.join().unwrap(), 2);
        assert!(done.get(), "{ending}");
    }
}
