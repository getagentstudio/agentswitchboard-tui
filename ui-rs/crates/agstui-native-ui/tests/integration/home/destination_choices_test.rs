//! Exercise workspace choice, folder selection and the native Model picker on FD 3.
use super::{SESSION, press_key, relay_server};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opencode_tui::Tui;
use opentui::app::{App, HeadlessOptions};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

const FIRST: &str = "01938a3e-7c2d-7a11-8b22-3344556655a1";
const SECOND: &str = "01938a3e-7c2d-7a11-8b22-334455666a04";
const LAUNCH: &str = "/projects/launch";
const ACTIVE: &str = "claude-haiku-5-5";

const OPUS: &str = "claude-opus-5-6";
const LEVELS: [&str; 4] = ["low", "medium", "high", "max"];

#[derive(Default)]
struct Peer {
    created: bool,
    submitted: Arc<AtomicBool>,
    switched: bool,
    effort_case: Option<EffortCase>,
}

impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint =
            json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let models = if let Some(case) = &self.effort_case {
            let mut offered = vec![
                json!({"id":"default","name":"Default (recommended)","efforts":case.levels}),
                json!({"id":"opus","name":"Opus","efforts":case.levels}),
            ];
            if case.levels.contains(&"default") {
                offered.push(json!({"id":"haiku","name":"Haiku","efforts":[]}));
            }
            Value::Array(offered)
        } else {
            json!([{"id":"default","name":"Default (recommended)","efforts":[]},
            {"id":"haiku","name":"Haiku","efforts":[]}])
        };
        let target = json!({"sessionId":"ses_child","endpoint":endpoint});
        Some(match name {
            "session_list" => {
                let id = if self.created { "ses_child" } else { SESSION };
                json!({"sessions":[{"sessionId":id,"machineId":"desktop","title":"Example","workspaceId":FIRST,"endpoint":endpoint}],
                    "machines":[{"machineId":"desktop","thisMac":true,"endpoints":[endpoint],"reachable":true}],
                    "workspaces":[{"machineId":"desktop","workspaceId":FIRST,"name":"Switchboard"},
                    {"machineId":"desktop","workspaceId":SECOND,"name":"Sunstack Workflows"}]})
            }
            "session_start_options" => {
                json!({"agents":[{"agentProgram":"claude","endpoint":endpoint,
                "modes":[],"models":models,"catalogue":"lastSeen"}],"folders":["/other"],"foldersTruncated":false})
            }
            "session_create" => {
                assert!(!self.created);
                assert_eq!(args["workingDirectory"], LAUNCH);
                assert_eq!(args["workspaceId"], SECOND);
                self.created = true;
                json!({"status":"created","target":target,"centralSessionId":args["operationId"],"providerEndpoint":endpoint})
            }
            "session_approvals_list" => json!({"status":"ready","items":[]}),
            "session_capabilities" => {
                let active = if self.effort_case.is_some() {
                    OPUS
                } else if self.switched {
                    "haiku"
                } else {
                    ACTIVE
                };
                let effort = self.effort_case.as_ref().and_then(|case| case.reported);
                json!({"agentProgram":"claude","state":"loaded","workingDirectory":LAUNCH,
                    "current":{"model":active,"mode":"auto","effort":effort},"models":models,
                    "modes":[{"id":"auto","name":"Auto"}],"skills":[],"commands":[],
                    "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                    "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})
            }
            "session_settings_change" => {
                if let Some(case) = &mut self.effort_case {
                    assert!(!case.changed);
                    assert_eq!(args["effort"], "low");
                    assert!(args["model"].is_null() && args["mode"].is_null());
                    case.changed = true;
                    case.reported = Some("low");
                    json!({"current":{"model":OPUS,"mode":"auto","effort":"low"},"applied":{"effort":"low"}})
                } else {
                    assert!(!self.switched);
                    assert_eq!(args["model"], "haiku");
                    self.switched = true;
                    json!({"current":{"model":"haiku","mode":"auto"},"applied":{"model":"haiku"}})
                }
            }
            "session_command_submit" => {
                assert!(
                    self.created
                        || self.switched
                        || self.effort_case.as_ref().is_some_and(|case| case.changed)
                );
                assert_eq!(
                    args["request"]["action"]["parts"][0]["text"],
                    if self.created { "hi" } else { "h" }
                );
                assert!(!self.submitted.swap(true, SeqCst));
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}})
            }
            _ => return None,
        })
    }
}

struct EffortCase {
    levels: [&'static str; 4],
    reported: Option<&'static str>,
    changed: bool,
}

fn drive(
    focus: bool,
    effort_case: Option<EffortCase>,
    mut step: impl FnMut(&Rc<Tui>, &str, bool) -> bool + 'static,
) -> Peer {
    crate::shell_schedule::one_worker!();
    let app = App::headless(HeadlessOptions {
        width: 120,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (stream, relay) = UnixStream::pair().unwrap();
    let mut peer = Peer {
        effort_case,
        ..Default::default()
    };
    let submitted = peer.submitted.clone();
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let options = CliOptions {
        session: focus.then(|| SESSION.parse().unwrap()),
        ..Default::default()
    };
    let result = run_with_stream(
        app,
        stream,
        options,
        Arc::new(ManualLinkClock::new()),
        Some(LAUNCH.into()),
        |ui| {
            let window = ui.weak();
            let mut frames = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                frames += 1;
                let screen = frame.text();
                assert!(frames < 300, "{screen}");
                if step(&ui, &screen, submitted.load(SeqCst)) {
                    seen.set(true);
                    cx.quit();
                } else {
                    cx.app().request_redraw();
                }
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(done.get());
    peer
}

fn dispatch(ui: &Rc<Tui>, command: &'static str) {
    let owner = ui.clone();
    ui.app.defer(move |_| {
        owner.keymap.dispatch(command, None);
    });
}

#[test]
fn first_message_keeps_launch_folder_but_explicit_folder_always_asks() {
    for explicit in [false, true] {
        let mut phase = 0;
        let peer = drive(false, None, move |ui, screen, submitted| {
            match phase {
                0 if screen.contains("Example") => press_key(&ui.app, "escape"),
                1 if !ui.dialogs.is_open()
                    && ui.local.catalog_ready()
                    && screen.contains("Claude · Auto") =>
                {
                    if explicit {
                        dispatch(ui, "switchboard.folder");
                    } else {
                        for key in ["h", "i", "enter"] {
                            press_key(&ui.app, key);
                        }
                    }
                }
                2 if screen.contains("Sunstack Workflows") => {
                    assert!(screen.contains("Switchboard"));
                    assert!(
                        !screen.contains("Workspace 55a1") && !screen.contains("Workspace 6a04")
                    );
                    press_key(&ui.app, "down");
                    press_key(&ui.app, "enter");
                }
                3 if screen.contains("Type a folder") => {
                    assert!(explicit, "unexpected Folder dialog: {screen}");
                    assert!(screen.contains("/other"));
                    return true;
                }
                3 if submitted => return true,
                _ => return false,
            }
            phase += 1;
            false
        });
        assert_eq!(peer.created, !explicit);
        assert_eq!(peer.submitted.load(SeqCst), !explicit);
    }
}

#[test]
fn versioned_claude_model_is_visible_but_only_aliases_are_selectable() {
    let mut phase = 0;
    let peer = drive(true, None, move |ui, screen, submitted| {
        match phase {
            0 if ui.local.catalog_ready() && screen.contains("Claude · Auto ·") => {
                assert!(
                    screen.contains("Claude · Auto · claude-haiku-5-5"),
                    "{screen}"
                );
                assert!(!screen.contains("Default (recommended)"));
                dispatch(ui, "model.list");
            }
            1 if screen.contains("Search models") && screen.contains("Haiku") => {
                assert!(screen.contains("Default (recommended)"), "{screen}");
                assert!(
                    screen
                        .lines()
                        .filter(|row| row.contains(ACTIVE))
                        .all(|row| row.contains("Claude · Auto ·")),
                    "{screen}"
                );
                for key in ["h", "a", "i", "k", "u", "enter"] {
                    press_key(&ui.app, key);
                }
            }
            2 if !ui.dialogs.is_open() && screen.contains("Claude · Auto · Haiku") => {
                press_key(&ui.app, "h");
                press_key(&ui.app, "enter");
            }
            3 if submitted
                && ui.data.read(|s| {
                    s.session(SESSION)
                        .and_then(|v| v.model.as_ref())
                        .is_some_and(|m| m.id == "haiku")
                }) =>
            {
                return true;
            }
            _ => return false,
        }
        phase += 1;
        false
    });
    assert!(peer.switched);
}

#[test]
fn versioned_claude_effort_cycles_to_low_before_submit() {
    for levels in [LEVELS, ["default", "low", "medium", "high"]] {
        for reported in [Some("high"), None] {
            let mut cycles = 0;
            let mut sent = false;
            let peer = drive(
                true,
                Some(EffortCase {
                    levels,
                    reported,
                    changed: false,
                }),
                move |ui, screen, submitted| {
                    if submitted {
                        return true;
                    }
                    if sent || !ui.local.catalog_ready() || !screen.contains(OPUS) {
                        return false;
                    }
                    if cycles == 0 {
                        assert_eq!(ui.local.variants(), levels);
                        assert_eq!(ui.local.variant().as_deref(), reported);
                    }
                    if ui.local.variant().as_deref() == Some("low") {
                        if screen
                            .lines()
                            .any(|line| line.contains(OPUS) && line.contains("low"))
                        {
                            sent = true;
                            press_key(&ui.app, "h");
                            press_key(&ui.app, "enter");
                        }
                    } else {
                        assert!(cycles < 5, "{screen}");
                        cycles += 1;
                        dispatch(ui, "variant.cycle");
                    }
                    false
                },
            );
            assert!(peer.effort_case.unwrap().changed);
            assert!(peer.submitted.load(SeqCst));
        }
    }
}
