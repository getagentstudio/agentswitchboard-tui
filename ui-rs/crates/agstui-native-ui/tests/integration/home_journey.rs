use super::*;
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
pub(super) fn home_journey(catalog: Catalog, order: Order) {
    exercise(catalog, order, None)
}

fn exercise(catalog: Catalog, order: Order, opening: Option<&'static [&'static str]>) {
    exercise_prompt(catalog, order, opening, false);
}

pub(super) fn home_skill(catalog: Catalog, order: Order) {
    exercise_prompt(catalog, order, None, true)
}

fn exercise_prompt(
    catalog: Catalog,
    order: Order,
    opening: Option<&'static [&'static str]>,
    skill: bool,
) {
    let reason = match catalog {
        Catalog::Refused => "Only the owner",
        Catalog::Older => "is older",
        _ => "The Mac didn't answer",
    };
    use std::{cell::Cell, rc::Rc};
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let clock = Arc::new(ManualLinkClock::new());
    let gate = ListGate::new(&app, order, true, None);
    let peer_gate = gate.clone();
    let mut scene = Scenario {
        catalog,
        reads: 0,
        changed: false,
        created: false,
        sent: Vec::new(),
        proxy: app.proxy(),
        hold_reply: false,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut scene),
            Some(peer_gate),
        );
        scene.sent
    });
    let observed = Rc::new(Cell::new(false));
    let done = observed.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        clock,
        None,
        |tui| {
            let mut phase = 0;
            let window = tui.weak();
            let no_choices = matches!(
                catalog,
                Catalog::Older | Catalog::Refused | Catalog::Malformed
            );
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = window.upgrade().unwrap();
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let home = matches!(&*tui.route(), opencode_tui::Route::Home);
                if opening.is_some() && phase == 2 && home {
                    assert!(
                        tui.toasts.current().is_none(),
                        "opening Home displayed {:?}",
                        tui.toasts.current().map(|toast| toast.message)
                    );
                }
                let send: &[&str] = if skill {
                    &[
                        "/", "m", "y", "-", "s", "k", "i", "l", "l", "space", "g", "o", "enter",
                    ]
                } else {
                    &["c", "h", "e", "c", "k", "enter"]
                };
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") && no_choices => &["escape"],
                    0 if screen.contains("Native test") => &["enter"],
                    1 if no_choices
                        && order == Order::KeysFirst
                        && gate.arrived()
                        && !tui.dialogs.is_open() =>
                    {
                        phase += 1;
                        send
                    }
                    1 if no_choices
                        && order == Order::ListsFirst
                        && !screen.contains("Native test") =>
                    {
                        assert!(!screen.contains("Switchboard · Gateway"));
                        phase += 1;
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("model.list", None);
                        });
                        return;
                    }
                    1 if screen.contains("Native transcript")
                        && (opening.is_none() || screen.contains("Claude · Code")) =>
                    {
                        opening.unwrap_or(&["ctrl+x", "n"])
                    }
                    2 if no_choices && screen.contains(reason) => {
                        tui.toasts.dismiss();
                        send
                    }
                    2 if home && order == Order::KeysFirst && gate.arrived() => send,
                    2 if home
                        && order == Order::ListsFirst
                        && !screen.contains("Models and modes appear after the first chat.")
                        && !screen.contains("Until then the agent uses its own.")
                        && screen.contains("Claude · Auto")
                        && !screen.contains("~/.")
                        && !screen.contains("session folder not reported")
                        && !screen.contains("on another Mac") =>
                    {
                        send
                    }
                    3 if no_choices && screen.contains(reason) && screen.contains("check") => &[],
                    3 if matches!(catalog, Catalog::Decline)
                        && screen.contains("Not started")
                        && screen.contains("Only an owner")
                        && screen.contains("check") =>
                    {
                        assert!(!screen.contains("Session unavailable"));
                        &[]
                    }
                    3 if matches!(catalog, Catalog::Create)
                        && matches!(&*tui.route(), opencode_tui::Route::Session { id }
                            if id.as_str() == "ses_child")
                        && screen.contains("Native transcript") =>
                    {
                        &[]
                    }
                    _ => return,
                };
                eprintln!("home phase {phase} order={order:?} catalog ready={} gate arrived={} agent={:?}",tui.local.catalog_ready(),gate.arrived(),tui.local.agent().map(|a|a.id.to_string()));
                phase += 1;
                if keys.is_empty() {
                    done.set(true);
                    cx.quit();
                    return;
                }
                let release = gate.clone();
                let submit = phase == 3;
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                    if submit {
                        release.release();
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
    let sent = server.join().unwrap();
    assert!(observed.get(), "{catalog:?} {order:?}, sent {sent:?}");
    if matches!(catalog, Catalog::Create) {
        assert_eq!(sent, [if skill { "/my-skill go" } else { "check" }]);
    } else {
        assert!(sent.is_empty());
    }
}

#[test]
fn slash_new_has_no_agent_notice() {
    exercise(
        Catalog::Create,
        Order::KeysFirst,
        Some(&["/", "n", "e", "w", "enter"]),
    );
}
#[test]
fn slash_clear_has_no_agent_notice() {
    exercise(
        Catalog::Create,
        Order::KeysFirst,
        Some(&["/", "c", "l", "e", "a", "r", "enter"]),
    );
}
#[test]
fn shortcut_has_no_agent_notice() {
    exercise(Catalog::Create, Order::KeysFirst, Some(&["ctrl+x", "n"]));
}

#[derive(Clone, Copy, Debug)]
enum FirstReport {
    NotLoaded,
    Unavailable,
    Refused,
    Loaded,
}

struct RetryReady(Duration);

struct StartClock {
    manual: ManualLinkClock,
    proxy: AppProxy,
    expected_wait: AtomicU64,
    reported: AtomicBool,
}

impl LinkClock for StartClock {
    fn now(&self) -> LinkInstant {
        self.manual.now()
    }

    fn now_unix_ms(&self) -> u64 {
        self.manual.now_unix_ms()
    }

    fn sleep_until(&self, deadline: LinkInstant) -> LinkSleep {
        let mut wait = self.manual.sleep_until(deadline);
        let delay = deadline.as_millis().saturating_sub(self.now_unix_ms());
        if delay == 0
            || self
                .expected_wait
                .compare_exchange(delay, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            return wait;
        }
        // Advance only once the prompt retry is actually waiting on the shared clock.
        let mut ready = Some(self.proxy.clone());
        Box::pin(std::future::poll_fn(move |cx| {
            let result = wait.as_mut().poll(cx);
            if result.is_pending()
                && let Some(proxy) = ready.take()
            {
                assert!(proxy.send(RetryReady(Duration::from_millis(delay))).is_ok());
            }
            result
        }))
    }
}

struct PlanStart {
    first_report: FirstReport,
    created: bool,
    reports: usize,
    submitted: bool,
    clock: Arc<StartClock>,
    requests: Vec<String>,
}

impl relay_server::Script for PlanStart {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint = json!({"endpointId":"antigravity-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let target = json!({"sessionId":"ses_child","endpoint":endpoint});
        let modes = json!([{"id":"auto","name":"Auto"},{"id":"plan","name":"Plan"}]);
        let models = json!([{"id":"hydrogen","name":"Gemini Hydrogen","efforts":[]}]);
        Some(match name {
            "session_list" => {
                let (id, title) = if self.created {
                    ("ses_child", "Created session")
                } else {
                    (relay_server::SESSION, "Native test")
                };
                json!({"sessions":[{"sessionId":id,"machineId":"desktop","title":title,
                    "workspaceId":WORKSPACE,"endpoint":endpoint}]})
            }
            "session_start_options" => {
                json!({"agents":[{"agentProgram":"antigravity","endpoint":endpoint,"modes":modes,
                    "models":models,"catalogue":"lastSeen"}],"folders":["/demo"],"foldersTruncated":false})
            }
            "session_create" => {
                assert!(!self.created);
                assert_eq!(args["agentProgram"], "antigravity");
                assert_eq!(args["mode"], "plan");
                assert_eq!(args["model"], "hydrogen");
                assert_eq!(args["endpoint"], endpoint);
                self.created = true;
                json!({"status":"created","target":target,"centralSessionId":args["operationId"],"providerEndpoint":endpoint})
            }
            "session_capabilities" => {
                assert!(self.created);
                assert_eq!(args["target"], target);
                self.reports += 1;
                if !self.submitted || self.clock.now_unix_ms() < 1000 {
                    match self.first_report {
                        FirstReport::Unavailable => {
                            return Some(
                                json!({"mcpResult":"error","kind":"unavailable","message":"try again"}),
                            );
                        }
                        FirstReport::Refused => return Some(json!({"kind":"refused"})),
                        _ => {}
                    }
                }
                let mut caps = json!({"agentProgram":"antigravity","state":"notLoaded","workingDirectory":"/demo",
                    "current":{},"modes":[],"models":[],"skills":[],"commands":[],
                    "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                    "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},
                        "fork":{"yes":true},"compact":{"yes":true}}});
                if self.submitted || matches!(self.first_report, FirstReport::Loaded) {
                    caps["state"] = json!("loaded");
                    caps["current"] = json!({"mode":"plan","model":"hydrogen"});
                    caps["modes"] = modes;
                    caps["models"] = models;
                    self.clock.reported.store(true, Ordering::SeqCst);
                }
                caps
            }
            "session_settings_change" => panic!("creation already applied the selection"),
            "session_approvals_list" => json!({"status":"ready","items":[]}),
            "session_command_submit" => {
                assert!(self.created && self.reports > 0 && !self.submitted);
                assert_eq!(args["target"], target);
                let request = &args["request"];
                assert_eq!(request["action"]["kind"], "autoPrompt");
                assert_eq!(
                    request["action"]["parts"],
                    json!([{"kind":"text","text":"check"}])
                );
                let id = request["requestId"].as_str().unwrap_or_default().to_owned();
                assert!(!id.is_empty() && !self.requests.contains(&id));
                self.requests.push(id);
                if matches!(self.first_report, FirstReport::Loaded) {
                    let (elapsed, next) = match self.requests.len() {
                        1 => (0, 150),
                        2 => (150, 300),
                        3 => (450, 0),
                        _ => panic!("prompt sent after acceptance"),
                    };
                    assert_eq!(self.clock.now_unix_ms(), elapsed);
                    if next != 0 {
                        self.clock.expected_wait.store(next, Ordering::SeqCst);
                        return Some(json!({"commandId":request["requestId"],
                            "outcome":{"kind":"refused","reason":"notAdmitted"}}));
                    }
                }
                self.submitted = true;
                json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":1}})
            }
            _ => return None,
        })
    }
}

#[test]
fn home_plan_start_survives_empty_not_loaded_report() {
    start_with_plan(FirstReport::NotLoaded);
}

#[test]
fn home_plan_start_survives_transient_capability_failure() {
    start_with_plan(FirstReport::Unavailable);
}

#[test]
fn home_plan_start_retries_refused_choices_after_submit() {
    start_with_plan(FirstReport::Refused);
}

#[test]
fn home_plan_start_retries_first_prompt_until_admitted() {
    start_with_plan(FirstReport::Loaded);
}

fn start_with_plan(first_report: FirstReport) {
    use std::{cell::Cell, rc::Rc};
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width: 120,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (stream, relay) = UnixStream::pair().unwrap();
    let clock = Arc::new(StartClock {
        manual: ManualLinkClock::new(),
        proxy: app.proxy(),
        expected_wait: AtomicU64::new(0),
        reported: AtomicBool::new(false),
    });
    let timer = clock.clone();
    app.on_message(move |cx, ready: &RetryReady| {
        timer.manual.advance(ready.0);
        cx.app().request_redraw();
    });
    let peer_clock = clock.clone();
    let server = std::thread::spawn(move || {
        let mut peer = PlanStart {
            first_report,
            created: false,
            reports: 0,
            submitted: false,
            clock: peer_clock,
            requests: vec![],
        };
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    run_with_stream(
        app, stream,
        CliOptions { machine: None, session: None, workspace: Some(WORKSPACE.parse().unwrap()) },
        clock.clone(), None,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            let mut budget = 600;
            let mut settled = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                assert!(budget > 0, "{first_report:?} phase {phase}: {screen}");
                budget -= 1;
                cx.app().request_redraw();
                assert!(!screen.contains("Failed to set up session")
                    && !screen.contains("The request could not be completed. Try again."), "{screen}");
                if let Some(toast) = ui.toasts.current() {
                    assert_ne!(toast.variant, opencode_tui_ui::toast::Variant::Error, "{}: {screen}",toast.message);
                }
                match phase {
                    0 if screen.contains("Native test") => cx.app().defer(|cx| {
                        cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap()));
                    }),
                    1 if !ui.dialogs.is_open() && ui.local.catalog_ready()
                        && screen.contains("Antigravity · Auto") => cx.app().defer(move |_| {
                            ui.keymap.dispatch("agent.cycle", None);
                        }),
                    2 if screen.contains("Antigravity · Plan") => cx.app().defer(move |_| {
                        let mut model = ui.local.current().unwrap();
                        model.model_id = "hydrogen".into();
                        ui.local.toggle_favorite(&model);
                        ui.keymap.dispatch("model.cycle_favorite", None);
                    }),
                    3 if screen.lines().any(|row|row.contains("Antigravity · Plan") && row.contains("Gemini Hydrogen")) => {
                        assert!(matches!(&*ui.route(),opencode_tui::Route::Home));
                        cx.app().defer(|cx| {
                            for key in ["c","h","e","c","k","enter"] {
                                cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    4 if matches!(&*ui.route(), opencode_tui::Route::Session{id} if id.as_str()=="ses_child")
                        && screen.contains("Native transcript") => {
                        if matches!(first_report, FirstReport::Unavailable | FirstReport::Refused) {
                            if clock.now_unix_ms() == 0 {
                                clock.manual.advance(Duration::from_secs(1));
                                return;
                            }
                            if !clock.reported.load(Ordering::SeqCst) {
                                return;
                            }
                            let correct = screen.lines().any(|line|
                                line.contains("Antigravity · Plan") && line.contains("Gemini Hydrogen")
                                && line.matches("Antigravity").count() == 1 && !line.contains("Last known"));
                            if settled == 0 && !correct {
                                return;
                            }
                            assert!(correct, "{screen}");
                            settled += 1;
                            if settled < 10 {
                                return;
                            }
                        }
                        seen.set(true);
                        cx.quit();
                    }
                    _ => return,
                }
                phase += 1;
            });
        }
    ).unwrap();
    let peer = server.join().unwrap();
    assert_eq!(
        peer.requests.len(),
        if matches!(first_report, FirstReport::Loaded) {
            3
        } else {
            1
        }
    );
    if matches!(
        first_report,
        FirstReport::Unavailable | FirstReport::Refused
    ) {
        assert!(peer.reports >= 2 && peer.clock.reported.load(Ordering::SeqCst));
    }
    assert!(
        done.get() && peer.submitted,
        "{first_report:?}, reports={}",
        peer.reports
    );
}
