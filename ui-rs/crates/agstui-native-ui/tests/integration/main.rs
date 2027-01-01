// Clippy uses test context for the relay fixture's assertion helpers.
#![cfg(test)]
#[path = "../support/shell_schedule.rs"]
mod shell_schedule;

#[path = "video_decoder_test.rs"]
mod video_decoder;

mod attachment_prompt;
mod daemon_return;
#[path = "dialog_focus_test.rs"]
mod dialog_focus;
#[path = "form_navigation_test.rs"]
mod form_navigation;
#[path = "home/launch_catchup_test.rs"]
mod launch_catchup;
mod list_order;
mod live_claude;
mod live_prompt;
#[path = "home/login_recovery_test.rs"]
mod login_recovery;
mod mode_wait;
mod prompt_catalog;
mod reconnect_history;
mod relay_server;
mod reported_choices;
mod scripted_gateway;
#[path = "search_navigation_test.rs"]
mod search_navigation;
mod selection_recovery;
mod selection_relay;
#[path = "session_lookup_test.rs"]
mod session_lookup;
#[path = "stopping_prompt_test.rs"]
mod stopping_prompt;
mod turn_footer;
mod watched_approvals;
mod watched_turn;
mod native_shell {
    use super::relay_server;
    use agentstudio_test_support::ManualLinkClock;
    use agstui_native_ui::{CliOptions, StartupError, run_with_stream};
    use opentui::app::App;
    use opentui::input::{Event, KeyEvent};
    use relay_server::WORKSPACE;
    use std::{
        cell::Cell,
        net::Shutdown,
        os::unix::net::UnixStream,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    #[test]
    fn list_before_mount_and_keep_the_draft_on_relay_eof() {
        exercise_shell(false);
    }
    #[test]
    fn gateway_error_is_a_refreshable_picker() {
        exercise_shell(true);
    }

    #[test]
    fn already_decided_refreshes_the_native_question_without_local_reply_events() {
        use adapter_api::generated::{EventKind, V2Event};
        use relay_server::SESSION;
        crate::shell_schedule::one_worker!();
        let app = App::headless(Default::default()).unwrap();
        crate::shell_schedule::schedule_ui(&app);
        let (ui, relay) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || relay_server::serve(relay, Arc::default(), false));
        let replies = Rc::new(Cell::new(0));
        let count = replies.clone();
        let done = Rc::new(Cell::new(false));
        let cleared = done.clone();
        let mut subscription = None;
        let decisions = Arc::new(ManualLinkClock::new());
        let result = run_with_stream(
            app,
            ui,
            CliOptions {
                machine: None,
                session: None,
                workspace: Some(WORKSPACE.parse().unwrap()),
            },
            decisions.clone(),
            None,
            |tui| {
                subscription = Some(opencode_tui::features::events::subscribe(
                    tui,
                    [
                        EventKind::PermissionReplied,
                        EventKind::FormReplied,
                        EventKind::FormCancelled,
                    ],
                    move |_, event| {
                        if matches!(
                            event,
                            V2Event::PermissionReplied(_)
                                | V2Event::FormReplied(_)
                                | V2Event::FormCancelled(_)
                        ) {
                            count.set(count.get() + 1);
                        }
                    },
                ));
                let weak = tui.weak();
                let mut step = 0;
                tui.app.on_headless_frame(move |cx, frame| {
                    let tui = weak.upgrade().unwrap();
                    let screen = (0..frame.height).map(|y|frame.row(y)).collect::<String>();
                    let key = match step {
                        0 if screen.contains("Native test") => "enter",
                        1 if screen.contains("Native transcript") && (screen.contains("Which notebook?") || screen.contains("asks:")) => "approvals",
                        2 if screen.contains("Read notebook") && screen.contains("Allow once") => {
                            // A second pending prompt is also absent from the next authoritative list.
                            let question: V2Event = serde_json::from_value(serde_json::json!({
                                "id":"evt_question","created":1,"type":"form.created",
                                "location":{"directory":agstui_opencode_transport::UNREPORTED_FOLDER},
                                "data":{"form":{"id":"q","sessionID":SESSION,
                                "title":"Which notebook?","fields":[{"key":"name","type":"string","title":"Name"}]}}
                            })).unwrap();
                            tui.data.apply([question]);
                            tui.data.read(|s| {
                                assert!(s.permissions(SESSION).is_empty());
                                assert!(!s.forms(SESSION,None).is_empty());
                            });
                            decisions.advance(std::time::Duration::from_millis(700));
                            "down"
                        }
                        3 if screen.contains("> Allow once") => "enter",
                        4 if tui.data.read(|s|s.forms(SESSION,None).is_empty()) => {
                            cleared.set(true);
                            cx.quit();
                            return;
                        }
                        _ => return,
                    };
                    eprintln!("approval frame {step}: dispatch {key}");
                    step+=1;
                    cx.app().defer(move |cx|if key=="approvals"{tui.keymap.dispatch("switchboard.approvals",None);} else {cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))});
                });
                let _watchdog = tui.app.set_timeout(Duration::from_secs(10), |cx| cx.quit());
            },
        );
        assert_eq!(result, Ok(()));
        server.join().unwrap();
        assert_eq!(replies.get(), 0);
        assert!(done.get(), "OpenCode's question list must clear");
    }

    #[test]
    fn enter_on_an_empty_mac_asks_once_and_recovers_the_draft_after_an_unknown_start() {
        choose_before_start(false);
    }
    #[test]
    fn queue_on_an_empty_mac_uses_the_same_folder_question_and_retry() {
        choose_before_start(true);
    }

    fn choose_before_start(queue: bool) {
        crate::shell_schedule::one_worker!();
        let app = App::headless(Default::default()).unwrap();
        crate::shell_schedule::schedule_ui(&app);
        let (ui, relay) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || relay_server::serve_empty(relay));
        let finished = Rc::new(Cell::new(false));
        let seen = finished.clone();
        let result = run_with_stream(
            app,
            ui,
            CliOptions {
                machine: None,
                session: None,
                workspace: None,
            },
            Arc::new(ManualLinkClock::new()),
            None,
            |tui| {
                let mut phase = 0;
                tui.app.on_headless_frame(move |cx, frame| {
                    let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                    let keys: &[&str] = match phase {
                        0 if screen.contains("No sessions") => &["escape"],
                        1 if !screen.contains("No sessions") => &["d", "r", "a", "f", "t"],
                        2 if queue && screen.contains("draft") => &["ctrl+x", "enter"],
                        2 if screen.contains("draft") => &["enter"],
                        3 if screen.contains("Workspace 0123")
                            && screen.contains("Garden")
                            && !screen.contains(WORKSPACE) =>
                        {
                            &["enter"]
                        }
                        4 if screen.contains("Folder") && screen.contains("/demo") => &["enter"],
                        5 if screen.contains("Not known yet")
                            && screen.contains("Press Enter")
                            && screen.contains("draft") =>
                        {
                            &["enter"]
                        }
                        6 if screen.contains("Not started")
                            && screen.contains("Only an owner")
                            && screen.contains("draft") =>
                        {
                            seen.set(true);
                            cx.quit();
                            return;
                        }
                        _ => return,
                    };
                    eprintln!("observed home frame {phase}");
                    phase += 1;
                    cx.app().defer(move |cx| {
                        for key in keys {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                        }
                    });
                });
                let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                    let frame = cx.app().capture().unwrap();
                    for row in 0..frame.height {
                        eprintln!("{}", frame.row(row));
                    }
                    cx.quit();
                });
            },
        );
        assert_eq!(result, Ok(()));
        let attempts = server.join().unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0], attempts[1]);
        assert!(finished.get());
    }

    fn exercise_shell(error: bool) {
        crate::shell_schedule::one_worker!();
        let app = App::headless(Default::default()).unwrap();
        crate::shell_schedule::schedule_ui(&app);
        let (ui, relay) = UnixStream::pair().unwrap();
        let end = relay.try_clone().unwrap();
        let ready = Arc::new(AtomicBool::new(false));
        let sent = ready.clone();
        let server = std::thread::spawn(move || relay_server::serve(relay, sent, error));
        let seen = Rc::new(Cell::new(false));
        let observed = seen.clone();
        let timed_out = Rc::new(Cell::new(false));
        let mut retained = None;
        let mounted = Rc::new(std::cell::RefCell::new(
            std::rc::Weak::<opencode_tui::Tui>::new(),
        ));
        let current = mounted.clone();
        let mut route_before_jump = None;
        let mut phase = 0;
        app.on_headless_frame(move |cx, frame| {
            let screen = (0..frame.height)
                .map(|y| frame.row(y))
                .collect::<Vec<_>>()
                .join("\n");
            let keys: &[&str] = match (error, phase) {
                (true, 0)
                    if screen.contains("Sessions unavailable")
                        && screen.contains("Press r to retry") =>
                {
                    &["escape"]
                }
                (true, 1) if !screen.contains("Sessions unavailable") => &["d", "r", "a", "f", "t"],
                (false, 0)
                    if screen.contains("Partial list")
                        && screen.contains("Native test")
                        && screen.contains("Workspace 0123")
                        && !screen.contains(WORKSPACE) =>
                {
                    &["enter"]
                }
                (false, 1)
                    if screen.contains("Native transcript")
                        && (screen.contains("Which notebook?") || screen.contains("asks:")) =>
                {
                    &["command:approvals"]
                }
                (false, 2)
                    if screen.contains("Approval 1/2")
                        && screen.contains("Read notebook")
                        && screen.contains("Allow once")
                        && !screen.contains("Allow always") =>
                {
                    &["tap:Next"]
                }
                (false, 3)
                    if screen.contains("Which notebook?") && screen.contains("Question 1 of 1") =>
                {
                    &["escape"]
                }
                (false, 4)
                    if screen.contains("Native transcript")
                        && !screen.contains("Question 1 of 1") =>
                {
                    &["command:sessions"]
                }
                (false, 5) if screen.contains("Partial list") && screen.contains("Native test") => {
                    &["escape"]
                }
                (false, 6)
                    if screen.contains("Native transcript") && !screen.contains("Partial list") =>
                {
                    &["command:search"]
                }
                (false, 7) if screen.contains("Search sessions") => &["paste-needle"],
                (false, 8) if screen.contains("Search sessions") && screen.contains("needle") => {
                    assert_eq!(
                        current
                            .borrow()
                            .upgrade()
                            .unwrap()
                            .textarea
                            .borrow()
                            .as_ref()
                            .unwrap()
                            .text(),
                        ""
                    );

                    assert!(!screen.contains("bytes"));
                    &["enter"]
                }
                (false, 9) if screen.contains("match in history") => {
                    route_before_jump = Some(current.borrow().upgrade().unwrap().route());
                    &["enter"]
                }
                (false, 10) => {
                    let tui = current.borrow().upgrade().unwrap();
                    // Even a same-session remount replaces the route. Check its request
                    // once, before layout saves the first visible row over the hit.
                    if let Some(previous) = &route_before_jump
                        && !Rc::ptr_eq(previous, &tui.route())
                    {
                        let anchor = tui
                            .tabs
                            .scroll_anchor(&tui, relay_server::SESSION)
                            .expect("missing search anchor at remount");
                        assert_eq!(anchor.message, "saved:book:item:m120");
                        assert_eq!(anchor.screen_y, 2.0);
                        route_before_jump = None;
                    }
                    if route_before_jump.is_some() || !screen.contains("Earlier passage 120") {
                        return;
                    }
                    assert!(!screen.contains("History row 150"));
                    &["tap:Jump to latest"]
                }
                (false, 11)
                    if !screen.contains("Search sessions")
                        && screen.contains("Native transcript")
                        && !screen.contains("Reload live tail") =>
                {
                    let tui = current.borrow().upgrade().unwrap();
                    assert!(
                        tui.tabs
                            .scroll_anchor(&tui, relay_server::SESSION)
                            .is_none()
                    );
                    &["d", "r", "a", "f", "t"]
                }
                (true, 2) | (false, 12) if screen.contains("draft") => &[],
                (true, 3) | (false, 13)
                    if screen.contains("Connection closed. Restart agstui.") =>
                {
                    assert!(screen.contains("draft"));
                    assert!(!screen.contains("Trying again"));
                    assert!(!screen.contains("Refresh · Reconnect"));
                    assert!(error || screen.contains("Native transcript"));
                    observed.set(true);
                    cx.quit();
                    return;
                }
                _ => return,
            };
            eprintln!("observed native frame {phase}");
            phase += 1;
            let shell = current.clone();
            if keys.is_empty() {
                end.shutdown(Shutdown::Both).unwrap();
            } else {
                cx.app().defer(move |cx| {
                    for key in keys {
                        if let Some(name) = key.strip_prefix("command:") {
                            shell
                                .borrow()
                                .upgrade()
                                .unwrap()
                                .keymap
                                .dispatch(&format!("switchboard.{name}"), None);
                            continue;
                        }
                        if let Some(word) = key.strip_prefix("tap:") {
                            crate::shell_schedule::tap_word(cx.app(), word);
                            continue;
                        }
                        if *key == "paste-needle" {
                            cx.app().dispatch(Event::Paste("needle".into()));
                            continue;
                        }
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            }
        });
        let result = run_with_stream(
            app,
            ui,
            CliOptions {
                machine: None,
                session: None,
                workspace: Some(WORKSPACE.parse().unwrap()),
            },
            Arc::new(ManualLinkClock::new()),
            None,
            |tui| {
                assert!(
                    ready.load(Ordering::SeqCst),
                    "mounted before the first reply"
                );
                assert!(!tui.client_mcp.connected() && !tui.rich_media());
                assert!(
                    tui.storage().is_none()
                        && tui.state_dir().is_none()
                        && tui.cache_dir().is_none()
                );
                assert!(
                    tui.plugins
                        .entries()
                        .iter()
                        .any(|e| e.id == agstui_switchboard_plugin::PLUGIN_ID && e.active)
                );
                mounted.replace(Rc::downgrade(tui));
                retained = Some(tui.clone());
                let timed_out = timed_out.clone();
                let _watchdog = tui.app.set_timeout(Duration::from_secs(5), move |cx| {
                    timed_out.set(true);
                    let frame = cx.app().capture().unwrap();
                    for row in 0..frame.height {
                        eprintln!("{}", frame.row(row));
                    }
                    cx.quit();
                });
            },
        );
        assert!(
            !timed_out.get(),
            "shell failed to preserve the draft and explain the closed relay before the watchdog"
        );
        assert_eq!(result, Ok(()));
        assert!(seen.get());
        assert!(
            !retained
                .unwrap()
                .plugins
                .entries()
                .iter()
                .any(|e| e.id == agstui_switchboard_plugin::PLUGIN_ID && e.active)
        );
        server.join().unwrap();
    }

    #[test]
    fn stalling_relay_cannot_enter_the_shell() {
        crate::shell_schedule::one_worker!();
        let runtime = tokio::runtime::Handle::current();
        let (ui, mut peer) = UnixStream::pair().unwrap();
        let clock = Arc::new(ManualLinkClock::new());
        let (tx, rx) = std::sync::mpsc::channel();
        let client = std::thread::spawn(move || {
            let _entered = runtime.enter();
            run_with_stream(
                crate::shell_schedule::default_app(),
                ui,
                Default::default(),
                clock,
                None,
                move |tui| {
                    tx.send(()).unwrap();
                    tui.app.quit();
                },
            )
        });
        use std::io::Read;
        let mut head = [0; 9];
        peer.read_exact(&mut head).unwrap();
        assert_eq!(head, [1, 0, 0, 0, 1, 0, 0, 0, 0]);
        assert!(matches!(
            rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        drop(peer);
        assert_eq!(client.join().unwrap(), Err(StartupError::Relay));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn stalled_list_timeout_allows_shell_on_a_live_relay() {
        use std::io::Read;
        crate::shell_schedule::one_worker!();
        let (ui, mut peer) = UnixStream::pair().unwrap();
        let clock = Arc::new(ManualLinkClock::new());
        let advance = clock.clone();
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let mut head = [0; 9];
            peer.read_exact(&mut head).unwrap();
            assert_eq!(head, [1, 0, 0, 0, 1, 0, 0, 0, 0]);
            advance.advance(Duration::from_secs(25));
            let _ = hold.recv();
        });
        let mut mounted = false;
        let result = run_with_stream(
            crate::shell_schedule::default_app(),
            ui,
            Default::default(),
            clock,
            None,
            |tui| {
                mounted = true;
                tui.app.defer(|cx| cx.quit());
            },
        );
        drop(release);
        server.join().unwrap();
        assert!(mounted);
        assert_eq!(result, Ok(()));
    }

    #[tokio::test]
    async fn desktop_connectors_refuse_remote_connections() {
        use adapter_api::{client_mcp, pty};
        use agstui_opencode_transport::{RefusingClientMcpConnector, RefusingPtyConnector};
        let url = url::Url::parse("ws://switchboard.invalid").unwrap();
        assert!(
            matches!(client_mcp::Connector::open(&RefusingClientMcpConnector,url.clone(),vec![]).await,Err(e) if e=="client MCP disabled")
        );
        assert!(
            matches!(pty::Connector::open(&RefusingPtyConnector,url).await,Err(e) if e=="remote PTY disabled")
        );
    }
}
