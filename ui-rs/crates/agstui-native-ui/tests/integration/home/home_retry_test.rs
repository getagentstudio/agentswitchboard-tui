//! Drive Home after visiting Antigravity, through the actual shell and FD 3.
use super::*;
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug)]
enum Start {
    RefuseAuto,
    RefusePlan,
    ImmediateRetry,
    Accept,
    CancelPicture(&'static str),
    PickAfterNew,
    PickAfterRefusal,
    EscapeAfterRefusal,
}

struct StartPeer {
    case: Start,
    clock: Arc<StartClock>,
    creates: Vec<Value>,
    refusals: usize,
    prompts: usize,
    gate: ListGate,
}

impl relay_server::Script for StartPeer {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint =
            |id: &str| json!({"endpointId":id,"serviceId":"00000000-0000-0000-0000-000000000001"});
        let prior = endpoint("antigravity-local");
        let claude = endpoint("claude-local");
        let modes = json!([{"id":"auto","name":"Auto"},{"id":"plan","name":"Plan"}]);
        let previous = json!([{"id":"hydrogen","name":"Gemini Hydrogen","efforts":[]}]);
        let models = json!([{"id":"haiku","name":"Haiku","efforts":[]}]);
        Some(match name {
            "session_list" => {
                let mut rows = vec![
                    json!({"sessionId":relay_server::SESSION,"machineId":"desktop",
                    "title":"Native test","workspaceId":WORKSPACE,"endpoint":prior}),
                ];
                if !self.creates.is_empty() {
                    rows.push(
                        json!({"sessionId":"ses_child","machineId":"desktop","title":"Created",
                        "workspaceId":WORKSPACE,"endpoint":claude}),
                    );
                }
                json!({"sessions":rows})
            }
            "session_start_options" => json!({"agents":[
                {"agentProgram":"antigravity","endpoint":prior,"modes":modes,"models":previous,"catalogue":"lastSeen"},
                {"agentProgram":"claude","endpoint":claude,"modes":modes,"models":models,"catalogue":"lastSeen"}
            ],"folders":["/demo"],"foldersTruncated":false}),
            "session_create" => {
                self.creates.push(args.clone());
                if self.creates.len() == 2 || matches!(self.case, Start::PickAfterNew) {
                    self.clock.reported.store(true, Ordering::SeqCst);
                    return Some(
                        json!({"status":"refused","reason":"creatorNotAllowed","detail":"Refused"}),
                    );
                }
                json!({"status":"created","target":{"sessionId":"ses_child","endpoint":args["endpoint"]},
                    "centralSessionId":args["operationId"],"providerEndpoint":args["endpoint"]})
            }
            "session_capabilities" => {
                let child = args["target"]["sessionId"] == "ses_child";
                if child && !matches!(self.case, Start::Accept) {
                    self.refusals += 1;
                    if matches!(self.case, Start::CancelPicture(_)) {
                        self.clock.expected_wait.store(150, Ordering::SeqCst);
                    }
                    return Some(json!({"kind":"refused"}));
                }
                let (program, model, choices) = if child {
                    ("claude", "haiku", models)
                } else {
                    ("antigravity", "hydrogen", previous)
                };
                json!({"agentProgram":program,"state":"loaded","workingDirectory":"/demo",
                    "current":{"mode":"auto","model":model},"modes":modes,"models":choices,
                    "skills":[],"commands":[],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                    "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},
                        "fork":{"yes":true},"compact":{"yes":true}}})
            }
            "session_approvals_list" => json!({"status":"ready","items":[]}),
            "session_command_submit" => {
                self.prompts += 1;
                if self.prompts == 6
                    && matches!(
                        self.case,
                        Start::PickAfterRefusal | Start::EscapeAfterRefusal
                    )
                {
                    self.gate.hold_next("session_start_options");
                }
                assert_eq!(args["target"]["endpoint"], claude);
                assert_eq!(args["request"]["action"]["parts"][0]["text"], "check");
                let outcome = if matches!(self.case, Start::Accept) || self.prompts == 7 {
                    json!({"kind":"onRecord","receipt":1})
                } else {
                    if let Some(delay) = [150, 300, 500, 750, 1000].get(self.prompts - 1) {
                        self.clock.expected_wait.store(*delay, Ordering::SeqCst);
                    }
                    json!({"kind":"refused","reason":"notAdmitted"})
                };
                json!({"commandId":args["request"]["requestId"],"outcome":outcome})
            }
            key if key.starts_with("session_attachment_") => panic!("unexpected {key}"),
            _ => return None,
        })
    }
}

// Join the normal Home refresh. catalog_ready also accepts the invalidated
// model list left by the previous tab.
fn join_home_catalog(ui: Rc<opencode_tui::Tui>) -> Rc<Cell<bool>> {
    let joined = Rc::new(Cell::new(false));
    let complete = joined.clone();
    let app = ui.app.clone();
    app.defer(move |cx| {
        let at = opencode_tui::features::location::active(&ui);
        let reads = opencode_tui::prompt::metadata::sync(&ui.data, &at);
        cx.app().spawn(
            async move {
                for read in reads {
                    read.await.unwrap();
                }
            },
            move |cx, ()| {
                complete.set(true);
                cx.app().request_redraw();
            },
        );
    });
    joined
}

fn exercise_start(case: Start) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width: 120,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let clock = Arc::new(StartClock {
        manual: ManualLinkClock::new(),
        proxy: app.proxy(),
        expected_wait: AtomicU64::new(0),
        reported: AtomicBool::new(false),
    });
    let cancelled = Rc::new(Cell::new(false));
    let pressed = cancelled.clone();
    let timer = clock.clone();
    app.on_message(move |cx, ready: &RetryReady| {
        if let Start::CancelPicture(key) = case {
            assert_eq!(ready.0, Duration::from_millis(150));
            assert!(!pressed.replace(true));
            cx.app()
                .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
        } else {
            timer.manual.advance(ready.0);
        }
    });
    let (stream, relay) = UnixStream::pair().unwrap();
    let peer_clock = clock.clone();
    let gate = ListGate::new(&app, Order::KeysFirst, true, None);
    gate.allow_reply();
    let peer_gate = gate.clone();
    let server = std::thread::spawn(move || {
        let mut peer = StartPeer {
            case,
            clock: peer_clock,
            creates: vec![],
            refusals: 0,
            prompts: 0,
            gate: peer_gate.clone(),
        };
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut peer),
            Some(peer_gate),
        );
        peer
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let plan = matches!(case, Start::RefusePlan | Start::EscapeAfterRefusal);
    let label = if plan {
        "Claude · Plan"
    } else {
        "Claude · Auto"
    };
    let options = CliOptions {
        machine: None,
        session: None,
        workspace: Some(WORKSPACE.parse().unwrap()),
    };
    let timer = clock.clone();
    let mounted = move |tui: &Rc<opencode_tui::Tui>| {
        let weak = tui.weak();
        let mut phase = 0;
        let mut refresh = None;
        let mut budget = 1200;
        tui.app.on_headless_frame(move |cx, frame| {
            let ui = weak.upgrade().unwrap();
            let screen = frame.text();
            assert!(budget > 0, "{case:?} phase {phase}: {screen}");
            budget -= 1;
            cx.app().request_redraw();
            let home = matches!(*ui.route(), opencode_tui::Route::Home);
            let child = matches!(&*ui.route(), opencode_tui::Route::Session { id } if id.as_str() == "ses_child");
            let draft = || ui.textarea.borrow().as_ref().map(|a| a.text());
            let press = |keys: &'static [&'static str]| cx.app().defer(move |cx| {
                for key in keys {
                    cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                }
            });
            if matches!(case, Start::CancelPicture(_)) {
                assert!(!screen.contains("Failed to set up session"), "{screen}");
                if let Some(toast) = ui.toasts.current() {
                    assert_ne!(toast.variant, opencode_tui_ui::toast::Variant::Error, "{screen}");
                }
            }
            match phase {
                0 if screen.contains("Native test") => press(&["enter"]),
                1 if !home && screen.contains("Native transcript") && screen.contains("Antigravity") => {
                    // Leave with the prior chat's modes cached, not its initial
                    // provider-only placeholder. The next Home read stays held.
                    if matches!(case, Start::PickAfterNew | Start::PickAfterRefusal | Start::EscapeAfterRefusal)
                        && (!screen.contains("Antigravity · Auto")
                            || !ui.local.agents().iter().any(|row| row.id.as_str() == "Antigravity · Plan"))
                    {
                        return;
                    }
                    if matches!(case, Start::PickAfterNew) {
                        gate.hold_next("session_start_options");
                    }
                    if matches!(case, Start::CancelPicture(_)) {
                        ui.prompt.drafts.save(None, opencode_tui::prompt::draft::Draft {
                            prompt: json!({"text":"[Image 1] check", "files":[{"uri":format!("data:image/png;base64,{PNG}"),
                                "name":"small.png", "mention":{"start":0,"end":9,"text":"[Image 1]"}}],"mode":"normal"}),
                            cursor: u32::MAX,
                        });
                    }
                    press(&["ctrl+x", "n"]);
                }
                2 if matches!(case, Start::PickAfterNew) => {
                    phase = 7;
                    return;
                }
                2 if home && !ui.dialogs.is_open() && ui.local.catalog_ready()
                    && screen.contains("Antigravity · Auto") && screen.contains("/demo")
                    && ui.local.agents().iter().any(|row| row.id.as_str() == label) => {
                    cx.app().defer(move |_| {
                        for _ in ui.local.agents() {
                            ui.keymap.dispatch("agent.cycle", None);
                            if ui.local.agent().is_some_and(|row| row.id.as_str() == label) {
                                return;
                            }
                        }
                        panic!("could not cycle to {label}");
                    });
                }
                3 if home && screen.contains(label) => {
                    if matches!(case, Start::CancelPicture(_)) {
                        assert_eq!(draft().as_deref(), Some("[Image 1] check"));
                        press(&["enter"]);
                    } else {
                        press(&["c", "h", "e", "c", "k", "enter"]);
                    }
                }
                4 if matches!(case, Start::PickAfterRefusal | Start::EscapeAfterRefusal)
                    && home && draft().as_deref() == Some("check") && screen.contains("didn't admit") => {
                    phase = 7;
                    return;
                }
                7 if home && gate.arrived() && !ui.dialogs.is_open() && ui.local.agent().is_some() => {
                    cx.app().defer(move |_| {
                        ui.keymap.dispatch("agent.list", None);
                    });
                }
                8 if ui.dialogs.is_open() && screen.contains("Search agents") => {
                    if matches!(case, Start::EscapeAfterRefusal) {
                        press(&["escape"]);
                    } else {
                        assert!(screen.contains("Antigravity · Plan"), "{screen}");
                        press(&["a", "n", "t", "i", "g", "r", "a", "v", "i", "t", "y", "space", "p", "l", "a", "n", "enter"]);
                    }
                }
                9 if !ui.dialogs.is_open() => {
                    if !matches!(case, Start::EscapeAfterRefusal) {
                        assert_eq!(ui.local.agent().unwrap().id.as_str(), "Antigravity · Plan", "{screen}");
                    }
                    gate.release();
                    refresh = Some(join_home_catalog(ui.clone()));
                }
                10 if refresh.as_ref().is_some_and(|done| done.get()) && screen.contains("/demo") => {
                    let expected = if matches!(case, Start::EscapeAfterRefusal) {
                        "Claude · Auto"
                    } else {
                        "Antigravity · Plan"
                    };
                    assert!(screen.contains(expected), "expected {expected}: {screen}");
                    if matches!(case, Start::PickAfterNew) {
                        press(&["c", "h", "e", "c", "k", "enter"]);
                    } else {
                        assert_eq!(draft().as_deref(), Some("check"));
                        press(&["enter"]);
                    }
                }
                11 if clock.reported.load(Ordering::SeqCst) => {
                    seen.set(true);
                    cx.quit();
                }
                4 if matches!(case, Start::CancelPicture(_)) => {
                    if !home || !screen.contains("Cancelled") || draft().as_deref() != Some("[Image 1] check") {
                        return;
                    }
                    assert!(cancelled.get());
                    assert_eq!(clock.now_unix_ms(), 0);
                    assert!(screen.contains("Upload cancelled"), "{screen}");
                    seen.set(true);
                    cx.quit();
                }
                4 if matches!(case, Start::Accept) && child
                    && screen.contains("Claude · Auto") && screen.contains("Native transcript") => {
                    cx.app().defer(move |_| ui.show_session(relay_server::SESSION.into()));
                }
                5 if matches!(case, Start::Accept) && screen.contains("Antigravity · Auto") && screen.contains("Native transcript") => {
                    press(&["/", "n", "e", "w", "enter"]);
                }
                6 if home && ui.local.catalog_ready() && screen.contains("Antigravity · Auto") => {
                    seen.set(true);
                    cx.quit();
                }
                4 if matches!(case, Start::RefuseAuto | Start::RefusePlan | Start::ImmediateRetry) => {
                    if !home || !screen.contains("didn't admit") || draft().as_deref() != Some("check") {
                        return;
                    }
                    if !matches!(case, Start::ImmediateRetry) {
                        if !refresh.get_or_insert_with(|| join_home_catalog(ui.clone())).get() {
                            return;
                        }
                        assert!(screen.contains("Claude · Auto"), "{screen}");
                        assert!(!screen.contains("Antigravity · Auto"), "{screen}");
                    }
                    press(&["enter"]);
                }
                5 if clock.reported.load(Ordering::SeqCst)
                    || matches!(case, Start::RefuseAuto | Start::ImmediateRetry)
                    && child
                    && screen.contains("Native transcript") => {
                    seen.set(true);
                    cx.quit();
                }
                _ => return,
            }
            phase += 1;
        });
    };
    run_with_stream(app, stream, options, timer, None, mounted).unwrap();
    let peer = server.join().unwrap();
    assert!(done.get());
    if !matches!(case, Start::PickAfterNew) {
        assert_eq!(peer.creates[0]["agentProgram"], "claude");
        assert_eq!(peer.creates[0]["mode"], if plan { "plan" } else { "auto" });
    }
    match case {
        Start::RefuseAuto | Start::ImmediateRetry => {
            // Identical start arguments reuse the existing Claude session.
            assert!(peer.refusals > 0);
            assert_eq!(peer.prompts, 7);
            assert_eq!(peer.creates.len(), 1);
        }
        Start::PickAfterNew => {
            assert_eq!(peer.creates.len(), 1);
            assert_eq!(peer.creates[0]["agentProgram"], "antigravity");
            assert_eq!(peer.creates[0]["mode"], "plan");
        }
        Start::PickAfterRefusal => {
            assert!(peer.refusals > 0);
            assert_eq!(peer.prompts, 6);
            assert_eq!(peer.creates.len(), 2);
            assert_eq!(peer.creates[1]["agentProgram"], "antigravity");
            assert_eq!(peer.creates[1]["mode"], "plan");
        }
        Start::RefusePlan | Start::EscapeAfterRefusal => {
            assert!(peer.refusals > 0);
            assert_eq!(peer.prompts, 6);
            assert_eq!(peer.creates.len(), 2);
            assert_eq!(peer.creates[1]["agentProgram"], "claude");
            assert_eq!(peer.creates[1]["mode"], "auto");
        }
        Start::Accept => assert_eq!(peer.prompts, 1),
        Start::CancelPicture(_) => {
            assert_eq!(peer.refusals, 1);
            assert_eq!(peer.prompts, 0);
        }
    }
}

#[test]
fn refused_auto_retries_claude() {
    exercise_start(Start::RefuseAuto);
}

#[test]
fn immediate_enter_on_restored_draft_retries_claude() {
    exercise_start(Start::ImmediateRetry);
}

#[test]
fn refused_plan_retries_claude() {
    exercise_start(Start::RefusePlan);
}

#[test]
fn new_from_settled_antigravity_after_claude() {
    exercise_start(Start::Accept);
}

#[test]
fn escape_cancels_picture_admission() {
    exercise_start(Start::CancelPicture("escape"));
}

#[test]
fn ctrl_c_cancels_picture_admission() {
    exercise_start(Start::CancelPicture("ctrl+c"));
}

#[test]
fn picker_plan_wins_while_new_loads() {
    exercise_start(Start::PickAfterNew);
}

#[test]
fn picker_plan_wins_while_refused_draft_loads() {
    exercise_start(Start::PickAfterRefusal);
}

#[test]
fn picker_escape_keeps_carried_provider_after_refusal() {
    exercise_start(Start::EscapeAfterRefusal);
}
