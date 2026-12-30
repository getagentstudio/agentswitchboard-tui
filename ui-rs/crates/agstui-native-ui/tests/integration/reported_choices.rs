//! A mode change can cause the provider to choose a different model.
use super::{
    relay_server::{self, SESSION, WORKSPACE},
    watched_turn::Follow,
};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::{App, AppProxy},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct Peer {
    proxy: AppProxy,
    settings: usize,
    prompts: usize,
    changed: Arc<AtomicBool>,
}
impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn watch_opened(&mut self, id: u32, relay: &UnixStream) {
        assert!(
            self.proxy
                .send(Follow {
                    id,
                    relay: relay.try_clone().unwrap(),
                    sequence: 1
                })
                .is_ok()
        );
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint =
            json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let target = json!({"sessionId":SESSION,"endpoint":endpoint});
        Some(match name {
            "session_list" => {
                json!({"sessions":[{"sessionId":SESSION,"machineId":"desktop","title":"","workspaceId":WORKSPACE,"endpoint":endpoint}]})
            }
            "session_approvals_list" => json!({"status":"ready","items":[]}),
            "session_read_page" => json!({"kind":"ok","target":target,"page":{
                "asOf":{"kind":"savedHistory","historyId":"book","event":"1"},"pinId":"pin",
                "messages":[{"items":[{"id":"u1","order":"1","firstSeenAtMs":1,"body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":"Garden plans\nSecond line","cut":false}}}}]}],
                "older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}}),
            "session_capabilities" => {
                let model = if self.settings > 1 {
                    "opus"
                } else if self.settings == 0 || self.changed.load(Ordering::SeqCst) {
                    "sonnet"
                } else {
                    "haiku"
                };
                let mode = if self.settings == 0 {
                    "plan"
                } else {
                    "default"
                };
                eprintln!("reported {mode} {model}");
                json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo/projekt",
                "current":{"model":model,"mode":mode},
                "models":[{"id":"sonnet","name":"Sonnet","efforts":[]},{"id":"haiku","name":"Haiku","efforts":[]},{"id":"opus","name":"Opus","efforts":[]}],
                "modes":[{"id":"plan","name":"Plan"},{"id":"default","name":"Manual"}],"skills":[],"commands":[],
                "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})
            }
            "session_settings_change" => {
                self.settings += 1;
                if self.settings == 1 {
                    assert_eq!(
                        args,
                        &json!({"target":target,"mode":"default","model":null})
                    );
                    json!({"current":{"model":"sonnet","mode":"default"},"applied":{"mode":"default"}})
                } else {
                    assert_eq!(self.settings, 2);
                    assert_eq!(self.prompts, 2);
                    assert_eq!(args, &json!({"target":target,"mode":null,"model":"opus"}));
                    json!({"current":{"model":"opus","mode":"default"},"applied":{"model":"opus"}})
                }
            }
            "session_command_submit" => {
                self.prompts += 1;
                assert_eq!(
                    args["request"]["action"]["parts"][0]["text"],
                    self.prompts.to_string()
                );
                assert!(
                    self.proxy
                        .send(relay_server::PromptSeen(self.prompts))
                        .is_ok()
                );
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":self.prompts}})
            }
            _ => return None,
        })
    }
}

#[test]
fn newer_reports_reach_the_composer_without_overriding_a_pick() {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let sent = relay_server::prompt_count(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let changed = Arc::new(AtomicBool::new(false));
    let mut peer = Peer {
        proxy: app.proxy(),
        settings: 0,
        prompts: 0,
        changed: changed.clone(),
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let subscribed = Rc::new(RefCell::new(None));
    let stream = subscribed.clone();
    app.on_message(move |cx, follow: &Follow| {
        stream.replace(Some(Follow {
            id: follow.id,
            relay: follow.relay.try_clone().unwrap(),
            sequence: 1,
        }));
        cx.app().request_redraw();
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: Some(SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let raw = frame.text();
                let tab = frame.row(0);
                let mut stream = subscribed.borrow_mut();
                let Some(follow) = stream.as_mut() else { return };
                let reported = tui.data.read(|state|state.session(SESSION)
                    .and_then(|s|s.model.as_ref()).map(|m|m.id.clone()));
                let ready = !raw.contains("esc interrupt") && !raw.contains("Ready");
                let open = tui.dialogs.is_open();
                assert!(!raw.contains("◈ default") && !raw.contains("currentValue"));
                let keys: &[&str] = match phase {
                    0 if raw.contains("Claude · Plan · Sonnet") && tab.contains("Garden plans") => {
                        assert!(!tab.contains("Second line"));
                        &["/", "s","e","s","s","i","o","n","s","enter"]
                    }
                    1 if open && raw.contains("Garden plans") => &["escape"],
                    2 if !open => {
                        follow.send(json!({"kind":"titleChanged","title":"Late title"}));
                        &[]
                    }
                    3 if tab.contains("Late title") => {
                        cx.app().defer(move |_| { tui.keymap.dispatch("agent.list",None); });
                        &[]
                    }
                    4 if raw.contains("Search agents") => &["m","a","n","u","a","l","enter"],
                    5 if raw.contains("Claude · Manual") && !open => &["1","enter"],
                    6 if sent.get()==1 && ready && raw.contains("Claude · Manual · Haiku") => {
                        println!("updated {raw}");
                        &["2","enter"]
                    }
                    7 if sent.get()==2 && ready && tui.textarea.borrow().as_ref().is_some_and(|a|a.text().is_empty()) => {
                        follow.send(json!({"kind":"turnActivity","activity":"running","turnId":"two"}));
                        &[]
                    }
                    8 if raw.contains("esc interrupt") => {
                        let item = json!({"id":"a2","turn":"two","order":"2","firstSeenAtMs":2,
                            "body":{"kind":"assistant","group":{"id":"g","order":"2"},
                            "body":{"kind":"message","text":{"text":"Answer two","cut":false}}}});
                        follow.send(json!({"kind":"sessionItem","item":item}));
                        &[]
                    }
                    9 if raw.contains("Answer two") && raw.contains("Claude · Haiku") => {
                        cx.app().defer(move |_| { tui.keymap.dispatch("model.list",None); });
                        &[]
                    }
                    10 if raw.contains("Search models") => &["o","p","u","s","enter"],
                    11 if raw.contains("Claude · Manual · Opus") && !open => {
                        changed.store(true,Ordering::SeqCst);
                        let item = json!({"id":"mode","order":"3","firstSeenAtMs":3,
                            "body":{"kind":"session","body":{"kind":"settingChange","text":"default"}}});
                        follow.send(json!({"kind":"sessionItem","item":item}));
                        &[]
                    }
                    12 if reported.as_deref()==Some("sonnet") && raw.contains("Claude · Sonnet") => {
                        assert!(raw.contains("Claude · Manual · Opus"),"{raw}");
                        assert_eq!(raw.matches("Answer two").count(),1);
                        println!("corrected {raw}");
                        follow.send(json!({"kind":"turnActivity","activity":"ended","turnId":"two"}));
                        &[]
                    }
                    13 if ready => &["3","enter"],
                    14 if sent.get()==3 && reported.as_deref()==Some("opus") && ready => {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                eprintln!("phase {phase}");
                phase += 1;
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(
        done.get(),
        "changes {} prompts {}",
        peer.settings,
        peer.prompts
    );
    assert_eq!((peer.settings, peer.prompts), (2, 3));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChoiceJourney {
    Models,
    Agents,
    Variants,
    Scheduled,
    Unloaded,
}

impl ChoiceJourney {
    fn picker(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Agents => ("/agents", "Search agents", "Plan"),
            Self::Variants => ("/variants", "Select variant", "high"),
            _ => ("/models", "Search models", "Gemini Carbon"),
        }
    }
}

struct ChoiceFollowOpened;

struct ChoiceGateway {
    proxy: AppProxy,
    journey: ChoiceJourney,
    reads: Arc<std::sync::atomic::AtomicUsize>,
    options: usize,
}

impl relay_server::Script for ChoiceGateway {
    fn watch_opened(&mut self, _: u32, _: &UnixStream) {
        let _ = self.proxy.send(ChoiceFollowOpened);
    }

    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, _: &Value) -> Option<Value> {
        let unloaded = self.journey == ChoiceJourney::Unloaded;
        let endpoint = json!({"endpointId":"antigravity-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let models = json!([
            {"id":"gemini-4-neon","name":"Gemini Neon","efforts":["low","high"]},
            {"id":"gemini-4-carbon","name":"Gemini Carbon","efforts":["high"]}
        ]);
        let modes = json!([{"id":"code","name":"Code"},{"id":"plan","name":"Plan"}]);
        Some(match name {
            "session_list" if unloaded => json!({"partial":true,"sessions":[{
                "sessionId":SESSION,"machineId":"desktop","title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint
            }]}),
            "session_approvals_list" => json!({"status":"ready","items":[]}),
            "session_start_options" if unloaded => {
                self.options += 1;
                json!({"agents":[{"agentProgram":"antigravity","endpoint":endpoint,"modes":modes,
                    "models":models,"catalogue":"lastSeen"}],"folders":["/demo"],"foldersTruncated":false})
            }
            "session_capabilities" => {
                let previous = self.reads.fetch_add(1, Ordering::SeqCst);
                if !unloaded && previous == 0 {
                    // A malformed reply, not a link loss. The next read can succeed immediately.
                    return Some(json!({"unreadable":true}));
                }
                let mut caps = json!({"agentProgram":"codex","state":"loaded","workingDirectory":"/demo",
                    "current":{"model":"gemini-4-neon","mode":"code"},"models":models,"modes":modes,
                    "skills":[],"commands":[],
                    "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                    "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},
                        "fork":{"yes":true},"compact":{"yes":true}}});
                if unloaded {
                    caps["agentProgram"] = json!("antigravity");
                    caps["state"] = json!("notLoaded");
                    caps["current"] = json!({"mode":"code"});
                    caps["models"] = json!([]);
                    caps["modes"] = json!([]);
                }
                caps
            }
            _ => return None,
        })
    }
}

fn submit_picker(app: &App, slash: &str) {
    for key in slash.chars() {
        app.dispatch(Event::Key(KeyEvent::new(
            opentui::input::KeyCode::Char(key),
            opentui::input::Modifiers::NONE,
        )));
    }
    app.dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
}

fn exercise_choices(journey: ChoiceJourney) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width: 120,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let clock = Arc::new(ManualLinkClock::new());
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let following = Rc::new(Cell::new(false));
    let ready = following.clone();
    app.on_message(move |cx, _: &ChoiceFollowOpened| {
        ready.set(true);
        cx.app().request_redraw();
    });
    let mut gateway = ChoiceGateway {
        proxy: app.proxy(),
        journey,
        reads: reads.clone(),
        options: 0,
    };
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut gateway));
        gateway
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let count = reads.clone();
    run_with_stream(
        app,
        ui,
        CliOptions {
            session: None,
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        clock.clone(),
        None,
        |tui| {
            let weak = tui.weak();
            let (slash, title, choice) = journey.picker();
            let mut phase = 0;
            tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let raw = frame.text();
                let footer = raw.lines().find(|row| row.contains("Antigravity · Code"));
                let active = raw.contains("Native transcript") && ui.local.catalog_ready();
                match phase {
                    0 if raw.contains("Native test") => {
                        phase = 1;
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                        });
                    }
                    1 if active && journey == ChoiceJourney::Unloaded && footer.is_some() => {
                        assert!(footer.is_some_and(|row| row.contains("Default")), "{raw}");
                        assert!(!raw.contains("default (unavailable)"), "{raw}");
                        phase = 3;
                        cx.app().defer(move |cx| submit_picker(cx.app(), slash));
                    }
                    // The listed Codex chat starts follow after the initial probe settles.
                    // The transcript alone may render before that read has even started.
                    1 if active && following.get() && journey != ChoiceJourney::Unloaded => {
                        assert_eq!(count.load(Ordering::SeqCst), 1, "{raw}");
                        phase = 2;
                        if journey == ChoiceJourney::Scheduled {
                            clock.advance(Duration::from_secs(1));
                        } else {
                            cx.app().defer(move |cx| submit_picker(cx.app(), slash));
                        }
                    }
                    2 if active && raw.contains("Gemini Neon") && !ui.dialogs.is_open() => {
                        assert_eq!(count.load(Ordering::SeqCst), 2, "{raw}");
                        phase = 3;
                        cx.app().defer(move |cx| {
                            ui.toasts.dismiss();
                            submit_picker(cx.app(), slash);
                        });
                    }
                    3 if ui.dialogs.is_open() && raw.contains(title) => {
                        assert!(raw.contains(choice), "{raw}");
                        if journey == ChoiceJourney::Unloaded {
                            for row in ["Default", "Gemini Neon", "Gemini Carbon"] {
                                assert!(
                                    raw.lines().any(|line| line.trim_end().ends_with(row)
                                        && !line.contains("Antigravity ·")),
                                    "missing {row}: {raw}"
                                );
                            }
                        }
                        observed.set(true);
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    )
    .unwrap();
    let gateway = server.join().unwrap();
    assert!(
        done.get(),
        "{journey:?}: {} reads",
        reads.load(Ordering::SeqCst)
    );
    if journey == ChoiceJourney::Unloaded {
        assert!(gateway.options > 0);
    }
}

#[test]
fn choices_retry_models() {
    exercise_choices(ChoiceJourney::Models);
}

#[test]
fn choices_retry_agents() {
    exercise_choices(ChoiceJourney::Agents);
}

#[test]
fn choices_retry_variants() {
    exercise_choices(ChoiceJourney::Variants);
}

#[test]
fn choices_retry_on_injected_clock_without_picker() {
    exercise_choices(ChoiceJourney::Scheduled);
}

#[test]
fn unloaded_chat_shows_default_and_endpoint_models() {
    exercise_choices(ChoiceJourney::Unloaded);
}
