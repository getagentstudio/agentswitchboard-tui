//! Drive the mounted picker and Home over the same FD 3 relay through sign-in.
use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opencode_tui::Tui;
use opentui::{
    app::{App, HeadlessOptions},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

const SIGNED_OUT: &str = "You are signed out on this Mac. Run: codex-router central login";
const RETRY: Duration = Duration::from_secs(3);

#[derive(Default)]
struct SignIn {
    signed_in: AtomicBool,
    lists: AtomicUsize,
    timers: AtomicUsize,
    reads: std::sync::Mutex<Vec<Value>>,
    clock: ManualLinkClock,
}

impl LinkClock for SignIn {
    fn now(&self) -> LinkInstant {
        self.clock.now()
    }
    fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }

    fn sleep_until(&self, deadline: LinkInstant) -> LinkSleep {
        // The next wait witnesses the UI receiving an otherwise identical refusal.
        if deadline == self.now().after(RETRY) {
            self.timers.fetch_add(1, SeqCst);
        }
        self.clock.sleep_until(deadline)
    }
}

struct Directory {
    state: Arc<SignIn>,
    startup: Startup,
}

impl relay_server::Script for Directory {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint = json!({"endpointId":"antigravity-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        match name {
            "session_list" => {
                self.state
                    .reads
                    .lock()
                    .ok()?
                    .push(args["directoryRead"].clone());
                self.state.lists.fetch_add(1, SeqCst);
                if !self.state.signed_in.load(SeqCst) {
                    let message = match self.startup {
                        Startup::HttpOutage => return None,
                        Startup::LinkUp => "Central could not be reached",
                        Startup::SignedOut => "login-required",
                    };
                    return Some(
                        json!({"mcpResult":"error","kind":"unavailable","message":message}),
                    );
                }
                let title = if args["directoryRead"] == "catchup" {
                    "Updated chat"
                } else {
                    "Recovered chat"
                };
                Some(
                    json!({"machines":[{"machineId":"desktop","thisMac":true,"endpoints":[endpoint],"reachable":true}],
                    "sessions":[{"sessionId":SESSION,"machineId":"desktop",
                    "title":title,"workspaceId":WORKSPACE,"endpoint":endpoint}]}),
                )
            }
            "session_start_options" => {
                assert!(self.state.signed_in.load(SeqCst));
                assert_eq!(args["workspaceId"], WORKSPACE);
                Some(
                    json!({"agents":[{"agentProgram":"antigravity","endpoint":endpoint,
                    "modes":[{"id":"auto","name":"Auto"},{"id":"plan","name":"Plan"}],
                    "models":[{"id":"hydrogen","name":"Gemini Hydrogen","efforts":[]}],
                    "catalogue":"lastSeen"}],"folders":["/demo"],"foldersTruncated":false}),
                )
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Startup {
    SignedOut,
    HttpOutage,
    LinkUp,
}

fn exercise(startup: Startup, mut step: impl FnMut(&Tui, &str, &SignIn) -> bool + 'static) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(HeadlessOptions {
        width: 120,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let state = Arc::new(SignIn::default());
    let mut peer = Directory {
        state: state.clone(),
        startup,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(
            relay,
            Arc::default(),
            matches!(startup, Startup::HttpOutage),
            None,
            Some(&mut peer),
        );
    });
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            workspace: Some(WORKSPACE.parse().unwrap()),
            ..Default::default()
        },
        state.clone(),
        matches!(startup, Startup::LinkUp).then(|| "/projects/launch".into()),
        |tui| {
            let window = tui.weak();
            let mut frames = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = window.upgrade().unwrap();
                let screen = frame.text();
                frames += 1;
                assert!(
                    frames < 300,
                    "lists={} timers={}\n{screen}",
                    state.lists.load(SeqCst),
                    state.timers.load(SeqCst)
                );
                if step(&tui, &screen, &state) {
                    done.set(true);
                    cx.quit();
                } else {
                    cx.app().request_redraw();
                }
            });
        },
    );
    assert_eq!(result, Ok(()));
    server.join().unwrap();
    assert!(finished.get());
}

fn press_key(app: &App, key: &'static str) {
    app.defer(move |cx| {
        cx.app()
            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
    });
}

#[test]
fn picker_retries_once_per_deadline_and_stops_after_login() {
    let mut phase = 0;
    exercise(Startup::SignedOut, move |ui, screen, state| {
        let lists = state.lists.load(SeqCst);
        let timers = state.timers.load(SeqCst);
        match phase {
            0 if screen.contains("Search sessions") => {
                assert!(screen.contains(SIGNED_OUT), "{screen}");
                assert!(screen.contains("Waiting for sign-in… · Press r to retry"));
                assert_eq!((lists, timers), (1, 1));
                ui.app.defer(|cx| cx.app().resize(48, 24).unwrap());
            }
            1 if ui.app.size().0 == 48 => {
                assert!(
                    screen.contains("You are signed out on this Mac."),
                    "{screen}"
                );
                assert!(screen.contains("Run: codex-router central login"));
                assert!(screen.contains("Waiting for sign-in… · r retry"));
                state.clock.advance(RETRY);
            }
            2 if timers >= 2 => {
                assert_eq!((lists, timers), (2, 2));
                assert!(screen.contains("Run: codex-router central login"));
                state.signed_in.store(true, SeqCst);
                state.clock.advance(RETRY);
            }
            3 if screen.contains("Recovered chat") => {
                assert!(!screen.contains("signed out") && !screen.contains("sign-in"));
                assert_eq!(lists, 3);
                assert_eq!(
                    *state.reads.lock().unwrap(),
                    ["cached", "awaitInitial", "awaitInitial"]
                );
                state.clock.advance(Duration::from_secs(30));
            }
            4 => {
                assert_eq!((lists, timers), (3, 2));
                assert!(screen.contains("Recovered chat"));
                return true;
            }
            _ => return false,
        }
        phase += 1;
        false
    });
}

#[test]
fn dismissed_picker_recovers_home_location_and_catalog() {
    let mut phase = 0;
    exercise(Startup::SignedOut, move |ui, screen, state| {
        match phase {
            0 if screen.contains("Search sessions") => press_key(&ui.app, "escape"),
            1 if !ui.dialogs.is_open() => {
                assert!(screen.contains(SIGNED_OUT), "{screen}");
                assert!(!screen.contains("Sessions unavailable"));
                ui.app.defer(|cx| cx.app().resize(48, 24).unwrap());
            }
            2 if ui.app.size().0 == 48 => {
                assert!(
                    screen.contains("Signed out · Run: codex-router central login"),
                    "{screen}"
                );
                state.signed_in.store(true, SeqCst);
                state.clock.advance(RETRY);
            }
            3 if ui.local.catalog_ready()
                && ui.local.current().is_some()
                && opencode_tui::features::location::active(ui).directory == "/demo" =>
            {
                assert!(!ui.dialogs.is_open());
                assert!(!screen.contains("Signed out") && !screen.contains("central login"));
                assert!(screen.contains("Antigravity"), "{screen}");
                assert_eq!(state.lists.load(SeqCst), 2);
                assert_eq!(state.timers.load(SeqCst), 1);
                return true;
            }
            _ => return false,
        }
        phase += 1;
        false
    });
}

#[test]
fn http_outage_allows_manual_retry_before_the_deadline() {
    let mut phase = 0;
    exercise(Startup::HttpOutage, move |ui, screen, state| {
        assert_eq!(state.timers.load(SeqCst), 1);
        match phase {
            0 if screen.contains("Search sessions") => {
                assert!(
                    screen.contains("Sessions unavailable · Press r to retry"),
                    "{screen}"
                );
                state.clock.advance(Duration::from_millis(2999));
            }
            1 => {
                assert_eq!(state.lists.load(SeqCst), 1);
                state.signed_in.store(true, SeqCst);
                press_key(&ui.app, "r");
            }
            2 if screen.contains("Recovered chat") => {
                assert_eq!(state.lists.load(SeqCst), 2);
                return true;
            }
            _ => return false,
        }
        phase += 1;
        false
    });
}

#[test]
fn phone_picker_keeps_the_whole_command_clickable_before_the_deadline() {
    let mut phase = 0;
    exercise(Startup::SignedOut, move |ui, screen, state| {
        match phase {
            0 if screen.contains(SIGNED_OUT) => {
                ui.app.defer(|cx| cx.app().resize(32, 24).unwrap());
            }
            1 if ui.app.size().0 == 32 => {
                assert!(
                    screen.contains("Run: codex-router central login"),
                    "{screen}"
                );
                state.signed_in.store(true, SeqCst);
                ui.app
                    .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "central"));
            }
            2 if screen.contains("Recovered chat") => {
                assert_eq!(state.now_unix_ms(), 0);
                assert_eq!(state.lists.load(SeqCst), 2);
                return true;
            }
            _ => return false,
        }
        phase += 1;
        false
    });
}

#[test]
fn link_up_revives_the_picker_and_home_with_working_shift_tab() {
    for manual in [false, true] {
        let mut phase = 0;
        exercise(Startup::LinkUp, move |ui, screen, state| {
            match phase {
                0 if screen.contains("Sessions unavailable") => {
                    assert_eq!(state.timers.load(SeqCst), 1);
                    state.signed_in.store(true, SeqCst);
                    if manual {
                        press_key(&ui.app, "r");
                    } else {
                        state.clock.advance(RETRY);
                    }
                }
                1 if screen.contains("Recovered chat") => press_key(&ui.app, "escape"),
                2 if !ui.dialogs.is_open()
                    && ui.local.catalog_ready()
                    && ui.local.current().is_some()
                    && screen.contains("Antigravity · Auto · Default")
                    && screen.contains("launch") =>
                {
                    assert_eq!(
                        opencode_tui::features::location::active(ui).directory,
                        "/projects/launch"
                    );
                    assert!(!screen.contains("~/."));
                    press_key(&ui.app, "shift+tab");
                }
                3 if screen.contains("Antigravity · Plan · Default") => {
                    assert_eq!(state.lists.load(SeqCst), 2);
                    assert_eq!(state.timers.load(SeqCst), 1);
                    return true;
                }
                _ => return false,
            }
            phase += 1;
            false
        });
    }
}

#[path = "destination_choices_test.rs"]
mod destination_choices;

#[test]
fn opening_sessions_after_recovery_keeps_a_complete_nonmatching_search() {
    let mut phase = 0;
    exercise(Startup::SignedOut, move |ui, screen, state| {
        if phase >= 1 {
            assert!(!screen.contains("Partial list"), "{screen}");
            assert!(!screen.contains("Session may still be loading"), "{screen}");
        }
        match phase {
            0 if screen.contains(SIGNED_OUT) => {
                state.signed_in.store(true, SeqCst);
                press_key(&ui.app, "r");
            }
            1 if screen.contains("Recovered chat") => press_key(&ui.app, "escape"),
            2 if !ui.dialogs.is_open() => {
                let weak = ui.weak();
                ui.app.defer(move |_| {
                    weak.upgrade()
                        .unwrap()
                        .keymap
                        .dispatch("switchboard.sessions", None);
                });
            }
            3 if screen.contains("Updated chat") => press_key(&ui.app, "z"),
            4 if screen.contains("No matching sessions") => {
                assert_eq!(
                    *state.reads.lock().unwrap(),
                    ["cached", "awaitInitial", "catchup"]
                );
                return true;
            }
            _ => return false,
        }
        phase += 1;
        false
    });
}
