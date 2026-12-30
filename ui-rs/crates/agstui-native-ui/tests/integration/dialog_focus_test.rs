use super::{
    list_order::{ListGate, Order},
    relay_server::{self, Script},
    selection_relay::{Choice, Peer},
};
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::App,
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Window {
    Folder,
    Waiting,
    Through,
    Reload,
    Chats,
    Request,
    Model,
    Mode,
    Effort,
}
struct Backend {
    peer: Peer,
    window: Window,
    decided: bool,
}
impl Script for Backend {
    fn queued(&self) -> bool {
        self.window == Window::Waiting
    }
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_command_submit" if self.window == Window::Waiting => {
                assert_eq!(args["request"]["action"]["kind"], "pullBackQueued");
                Some(
                    json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1},"routerReply":{"kind":"answered","ending":{"kind":"queueChanged","change":{"kind":"pulledBack","parts":[{"kind":"text","text":"returned"}]}}}}),
                )
            }
            "session_list" if self.window == Window::Chats => {
                let endpoint = json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"});
                Some(
                    json!({"partial":false,"sessions":[{"sessionId":relay_server::SESSION,"machineId":"desktop","title":"Native test","workspaceId":relay_server::WORKSPACE,"endpoint":endpoint},{"sessionId":"00000000-0000-7000-8000-000000000333","machineId":"desktop","title":"Old chat","workspaceId":relay_server::WORKSPACE,"endpoint":endpoint,"sessionState":"ended"}]}),
                )
            }

            "session_read_page" if args["selector"]["kind"] == "newestThroughHit" => {
                Some(json!({"kind":"ok","target":args["target"],"page":{
 "asOf":{"kind":"savedHistory","historyId":"book","event":"200"},"pinId":"pin",
 "messages":[{"items":[{"id":"m120","order":"120","firstSeenAtMs":10,"body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":"Opened passage","cut":false}}}}]}],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}}))
            }
            "session_approvals_list" if self.window == Window::Request && !self.decided => Some(
                json!({"status":"ready","items":[{"kind":"providerApproval","requestId":"r","title":"Read notebook","options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]}]}),
            ),
            "approval_decide" => {
                self.decided = true;
                None
            }
            _ => self.peer.reply(name, args),
        }
    }
}
fn key(app: &App, k: &str) {
    app.dispatch(Event::Key(KeyEvent::from_shortcut(k).unwrap()));
}
fn exercise(window: Window) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        app: opencode_tui::app::options(),
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let gate = ListGate::new(&app, Order::ListsFirst, false, None);
    gate.allow_reply();
    let delay = gate.clone();
    let (ui, relay) = UnixStream::pair().unwrap();
    let proxy = app.proxy();
    let server = std::thread::spawn(move || {
        let choice = match window {
            Window::Model => Choice::Model,
            Window::Effort => Choice::Effort,
            _ => Choice::Mode,
        };
        let mut backend = Backend {
            peer: Peer::new(choice, proxy),
            window,
            decided: false,
        };
        if window == Window::Folder {
            let mut attempts = Vec::new();
            relay_server::serve_ordered(
                relay,
                Arc::default(),
                false,
                Some(&mut attempts),
                None,
                Some(delay),
            );
            assert_eq!(attempts.len(), 1);
            return;
        }
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut backend),
            Some(delay),
        );
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let clock = Arc::new(agentstudio_test_support::ManualLinkClock::new());
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: (window != Window::Folder).then(|| relay_server::WORKSPACE.parse().unwrap()),
        },
        clock.clone(),
        None,
        |tui| {
            let weak = tui.weak();
            let expected = match window {
                Window::Folder => "draftxyz",
                Window::Through => "axyzb",
                _ => "xyz",
            };
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                let editor = || ui.textarea.borrow().as_ref().unwrap().text();
                let action = match phase {
                    0 if screen.contains("No sessions") => "escape",
                    1 if window == Window::Folder && !ui.dialogs.is_open() => "draft",
                    2 if screen.contains("Garden") => "tap:Workspace 0123",
                    3 if screen.contains("Folder") && screen.contains("/demo") => "close:/demo",
                    0 if screen.contains("Native test") => "enter",
                    1 if screen.contains("Native transcript") && screen.contains("Sonnet 4") => {
                        match window {
                            Window::Waiting if screen.contains("1 waiting") => "/waiting",
                            Window::Waiting => return,
                            Window::Chats => "/sessions",
                            Window::Request if screen.contains("asks:") => "tap:asks:",
                            Window::Request => return,
                            Window::Model => "/models",
                            Window::Mode => "/agents",
                            Window::Effort => "/variants",
                            _ => "tap:Search",
                        }
                    }
                    2 if window != Window::Chats && screen.contains("Search sessions") => "needle",
                    3 if screen.contains("match in history") && window == Window::Reload => "enter",
                    4 if screen.contains("Earlier passage 120") => "close:Jump to latest",
                    2 if window == Window::Chats && screen.contains("Archived (") => {
                        "tap:Archived ("
                    }
                    3 if window == Window::Chats && screen.contains("Old chat") => "tap:All (",
                    4 if window == Window::Chats && screen.contains("Native test") => {
                        "close:Native test"
                    }
                    3 if screen.contains("Open through latest") => "close:Open through latest",
                    2 if screen.contains("Waiting prompts") => "tap:attachment prompt",
                    3 if screen.contains("Take back") => "close:Take back",
                    2 if screen.contains("Allow once") => {
                        clock.advance(Duration::from_millis(700));
                        "tap:Allow once"
                    }
                    3 if screen.contains("> Allow once") => "enter",
                    2 if screen.contains("Search models") => "close:Opus",
                    2 if screen.contains("Search agents") => "close:Plan",
                    2 if screen.contains("Select variant") => "close:low",
                    10 if gate.arrived() => {
                        eprintln!("held {window:?}");
                        if window == Window::Request {
                            gate.release();
                            phase = 12;
                            return;
                        }
                        if !matches!(
                            window,
                            Window::Folder | Window::Mode | Window::Model | Window::Effort
                        ) {
                            assert_eq!(editor(), expected);
                        }
                        gate.release();
                        phase = 11;
                        return;
                    }
                    12 if !ui.dialogs.is_open() => {
                        assert!(opencode_plugin::Host::composer_focused(&*ui));
                        phase = 11;
                        cx.app().defer(|cx| {
                            for k in ["x", "y", "z"] {
                                key(cx.app(), k);
                            }
                        });
                        return;
                    }
                    11 if match window {
                        Window::Through => screen.contains("Opened passage"),
                        Window::Reload => screen.contains("Native transcript"),
                        Window::Request => screen.contains("xyz"),
                        Window::Folder => screen.contains("Not known yet"),
                        Window::Waiting => screen.contains("1 waiting"),
                        Window::Chats => screen.contains("Native transcript"),
                        _ => screen.contains("Not changed"),
                    } =>
                    {
                        assert_eq!(editor(), expected);
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                eprintln!("{window:?} {phase} {action}");
                phase += 1;
                if action.starts_with("close:") || (window == Window::Request && phase == 4) {
                    phase = 10;
                    gate.hold_next(match window {
                        Window::Through | Window::Reload => "session_read_page",
                        Window::Request => "approval_decide",
                        Window::Folder => "session_create",
                        Window::Waiting => "session_command_submit",
                        Window::Chats => "session_read_page",
                        _ => "session_settings_change",
                    });
                }
                cx.app().defer(move |cx| {
                    let app = cx.app();
                    if let Some(word) = action.strip_prefix("close:") {
                        crate::shell_schedule::tap_word(app, word);
                        assert!(!ui.dialogs.is_open());
                        assert!(opencode_plugin::Host::composer_focused(&*ui), "{window:?}");
                        for k in ["x", "y", "z"] {
                            key(app, k);
                        }
                        assert_eq!(
                            ui.textarea.borrow().as_ref().unwrap().text(),
                            expected,
                            "{window:?}"
                        );
                        if matches!(window, Window::Mode | Window::Model | Window::Effort) {
                            key(app, "enter");
                        }
                    } else if let Some(word) = action.strip_prefix("tap:") {
                        if window == Window::Through && word == "Search" {
                            for k in ["a", "b", "left"] {
                                key(app, k);
                            }
                        }
                        if word == "Search" {
                            ui.keymap.dispatch("switchboard.search", None);
                        } else {
                            crate::shell_schedule::tap_word(app, word);
                        }
                    } else {
                        if action == "escape" {
                            key(app, action);
                            return;
                        }
                        if action != "enter" {
                            for ch in action.chars() {
                                key(app, &ch.to_string());
                            }
                        }
                        key(app, "enter");
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit()
            });
        },
    );
    assert_eq!(result, Ok(()));
    server.join().unwrap();
    assert!(done.get());
}
#[test]
fn tap_through() {
    exercise(Window::Through);
}
#[test]
fn tap_reload() {
    exercise(Window::Reload);
}
#[test]
fn tap_chats() {
    exercise(Window::Chats);
}
#[test]
fn tap_request() {
    exercise(Window::Request);
}
#[test]
fn tap_mode() {
    exercise(Window::Mode);
}
#[test]
fn tap_model() {
    exercise(Window::Model);
}
#[test]
fn tap_effort() {
    exercise(Window::Effort);
}

#[test]
fn tap_waiting() {
    exercise(Window::Waiting);
}

#[test]
fn tap_folder() {
    exercise(Window::Folder);
}
