use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{
    cli_arguments::{Invocation, parse},
    run_with_query,
};
use serde_json::{Value, json};
use std::{os::unix::net::UnixStream, sync::Arc};

struct Directory;
impl relay_server::Script for Directory {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, _: &Value) -> Option<Value> {
        if name != "session_list" {
            return None;
        }
        let row = |id: &str, title: &str| {
            json!({"sessionId":id,"machineId":"desktop","title":title,"workspaceId":WORKSPACE,
            "endpoint":{"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"}})
        };
        Some(
            json!({"sessions":[row(SESSION,"Daily Lead"),row("10000000-0000-7000-8000-000000000222","Second Lead"),row("20000000-0000-7000-8000-000000000222","Unrelated")]}),
        )
    }
}

#[test]
fn named_session_launch_uses_the_directory_and_does_not_guess() {
    crate::shell_schedule::one_worker!();
    for query in ["dAiLy", "00000000-", "Lead", "absent"] {
        let Invocation::Lookup(options, query) = parse(
            [
                "--session".into(),
                query.into(),
                "--workspace".into(),
                WORKSPACE.into(),
            ]
            .into_iter(),
        )
        .unwrap() else {
            panic!("expected name lookup")
        };
        let app = crate::shell_schedule::default_app();
        let (ui, relay) = UnixStream::pair().unwrap();
        let server = std::thread::spawn(move || {
            relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut Directory))
        });
        let observed = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = observed.clone();
        let result = run_with_query(
            app,
            ui,
            options,
            Some(query.clone()),
            Arc::new(ManualLinkClock::new()),
            None,
            |tui| {
                let weak = tui.weak();
                tui.app.on_headless_frame(move |cx,frame|{
                let ui=weak.upgrade().unwrap();
                let text=frame.text();
                match query.as_str(){
                    "Lead" => {
                        if !text.contains("Daily Lead") || !text.contains("Second Lead"){return}
                        assert!(!text.contains("Unrelated"),"{text}");
                        assert!(matches!(&*ui.route(),opencode_tui::Route::Home));
                    }
                    "absent"=>{
                        if !text.contains("No matching session found") || !text.contains("Daily Lead"){return}
                        assert!(text.contains("absent"),"{text}");
                        assert!(text.contains("desktop"),"{text}");
                        assert!(ui.dialogs.is_open());
                        assert!(matches!(&*ui.route(),opencode_tui::Route::Home));
                    }
                    _=>assert!(matches!(&*ui.route(),opencode_tui::Route::Session{id} if id.as_str()==SESSION)),
                }
                seen.set(true);
                cx.quit();
            });
            },
        );
        assert_eq!(result, Ok(()));
        server.join().unwrap();
        assert!(observed.get());
    }
}

#[derive(Default)]
struct LoadingDirectory {
    reads: Vec<Value>,
    focused: bool,
}

impl relay_server::Script for LoadingDirectory {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_list" if !self.focused => {
                self.reads.push(args["directoryRead"].clone());
                if self.reads.len() == 1 {
                    return Some(json!({"sessions":[],"partial":true}));
                }
                assert_eq!(self.reads, ["cached", "awaitInitial"]);
                Directory.reply(name, args)
            }
            "session_focus" => {
                assert_eq!(self.reads, ["cached", "awaitInitial"]);
                assert_eq!(args["target"]["sessionId"], SESSION);
                self.focused = true;
                None
            }
            _ => Directory.reply(name, args),
        }
    }
}

#[test]
fn direct_open_awaits_the_initial_directory_before_deciding_an_absent_id() {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut directory = LoadingDirectory::default();
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut directory));
        directory
    });
    let observed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = observed.clone();
    let result = run_with_query(
        app,
        ui,
        agstui_native_ui::CliOptions {
            session: Some(SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        None,
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                assert!(!frame.text().contains("Session unavailable"));
                assert!(
                    matches!(&*ui.route(),opencode_tui::Route::Session{id} if id.as_str()==SESSION)
                );
                seen.set(true);
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    assert!(server.join().unwrap().focused);
    assert!(observed.get());
}

#[derive(Default)]
struct RecoveringDirectory {
    reads: Vec<Value>,
}

impl relay_server::Script for RecoveringDirectory {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        if name != "session_list" {
            return None;
        }
        self.reads.push(args["directoryRead"].clone());
        match self.reads.len() {
            1 | 3 => {
                let mut page = Directory.reply(name, args)?;
                page["sessions"].as_array_mut()?.truncate(1);
                page["partial"] = json!(true);
                Some(page)
            }
            4 | 6 => Some(
                json!({"mcpResult":"error","kind":"unavailable","message":"Directory unavailable"}),
            ),
            _ => Directory.reply(name, args),
        }
    }
}

fn check_directory_recovery(picker: bool) {
    use agstui_driving_core::{DirectoryState, SessionListViewState};
    use agstui_opencode_transport::{
        Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient, SwitchboardTransport,
    };
    crate::shell_schedule::one_worker!();
    let runtime = tokio::runtime::Handle::current();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut directory = RecoveringDirectory::default();
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut directory));
        directory.reads
    });
    ui.set_nonblocking(true).unwrap();
    let (mux, driver) = Fd3MuxClient::new(tokio::net::UnixStream::from_std(ui).unwrap());
    let driver = runtime.spawn(driver);
    runtime.block_on(async {
        let backend = Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)));
        let transport = SwitchboardTransport::new(
            Arc::new(backend),
            Arc::new(ManualLinkClock::new()),
            Arc::new(|| SESSION.into()),
            Default::default(),
        )
        .unwrap();
        let read = || async {
            if picker {
                transport.catchup_sessions().await
            } else {
                transport.refresh_sessions().await
            }
        };
        let state = || transport.with_driving_core(|core| core.directory_state());
        let assert_complete = || {
            transport.with_driving_core(|core| {
                assert_eq!(core.directory_state(), DirectoryState::Complete);
                let SessionListViewState::Loaded {
                    partial, sessions, ..
                } = core.session_list()
                else {
                    panic!("missing directory")
                };
                assert!(!partial);
                assert_eq!(sessions.len(), 3);
            })
        };
        assert!(transport.refresh_sessions().await);
        assert_eq!(state(), DirectoryState::Partial);
        assert!(read().await);
        assert_complete();

        assert!(transport.refresh_sessions().await);
        assert_eq!(state(), DirectoryState::Partial);
        assert!(!read().await);
        assert_eq!(
            state(),
            DirectoryState::Stale {
                was_complete: false
            }
        );
        assert!(read().await);
        assert_complete();

        assert!(!transport.catchup_sessions().await);
        assert_eq!(state(), DirectoryState::Stale { was_complete: true });
        assert!(read().await);
        assert_complete();
    });
    driver.abort();
    assert_eq!(
        server.join().unwrap(),
        [
            "cached",
            "awaitInitial",
            "cached",
            "awaitInitial",
            "awaitInitial",
            "catchup",
            "catchup"
        ]
    );
}

#[test]
fn home_retries_partial_directory_and_catches_up_complete_rows() {
    check_directory_recovery(false);
}

#[test]
fn picker_retries_partial_directory_and_catches_up_complete_rows() {
    check_directory_recovery(true);
}

#[derive(Default)]
struct PreviouslyCompleteDirectory {
    reads: Vec<Value>,
}

impl relay_server::Script for PreviouslyCompleteDirectory {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let mut reply = Directory.reply(name, args)?;
        let mode = &args["directoryRead"];
        self.reads.push(mode.clone());
        // The gateway completed its walk before a different screen lost a catch-up.
        reply["partial"] = json!(false);
        if mode != "catchup" {
            reply["sessions"].as_array_mut()?.truncate(1);
        }
        Some(reply)
    }
}

#[test]
fn fresh_screen_after_an_outage_fetches_new_chats_on_picker_open() {
    use opentui::input::{Event, KeyEvent};
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut directory = PreviouslyCompleteDirectory::default();
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut directory));
        directory.reads
    });
    let observed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = observed.clone();
    let result = agstui_native_ui::run_with_stream(
        app,
        ui,
        agstui_native_ui::CliOptions {
            workspace: Some(WORKSPACE.parse().unwrap()),
            ..Default::default()
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            let mut frames = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                frames += 1;
                assert!(frames < 300, "{screen}");
                assert!(!screen.contains("Partial list"), "{screen}");
                match phase {
                    0 if screen.contains("Daily Lead") => {
                        assert!(!screen.contains("Second Lead"));
                        ui.app.defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap()))
                        });
                        phase = 1;
                    }
                    1 if !ui.dialogs.is_open() => {
                        let window = ui.weak();
                        ui.app.defer(move |_| {
                            window
                                .upgrade()
                                .unwrap()
                                .keymap
                                .dispatch("switchboard.sessions", None);
                        });
                        phase = 2;
                    }
                    2 if screen.contains("Second Lead") => {
                        assert!(screen.contains("Daily Lead"), "{screen}");
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => {}
                }
                cx.app().request_redraw();
            });
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(server.join().unwrap(), ["cached", "catchup"]);
    assert!(observed.get());
}
