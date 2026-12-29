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
                    1 if open && raw.contains("> Garden plans") => &["escape"],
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
