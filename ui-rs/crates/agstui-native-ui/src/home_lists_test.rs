//! Gate the two independent OpenCode reads after the adapter's shared
//! session_start_options call. Everything else runs through the native shell.
use super::super::{ShutdownGuard, SwitchboardTransport, run_with_adapter};
use super::{
    App, Arc, Auth, BoxFuture, Cell, FIRST, Rc, Request, Response, Route, SECOND, TabCalls,
    Transport, Url, json, serve_tabs,
};
use agentstudio_test_support::ManualLinkClock;
use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
use opencode_tui::prompt::draft::Draft;
use opentui::{
    app::AppProxy,
    input::{Event, KeyEvent},
};
use serde_json::Value;
use std::sync::Mutex;
use tokio::sync::watch;

const WORKSPACE: &str = "01938a3e-7c2d-7a11-8b22-334455667755";
const OTHER: &str = "01938a3e-7c2d-7a11-8b22-334455667766";
const TEXT: &str = "[Image 1] describe";
const AGENTS: u8 = 1;
const MODELS: u8 = 2;
const BOTH: u8 = AGENTS | MODELS;
#[derive(Clone, Copy, Debug, PartialEq)]
enum Order {
    Handover,
    Picker(usize),
    Projects(usize),
    LateEvents,
    LateRetry,
    CarryAgent,
    CycleAgent,
    Gone,
    LateSuccess,
    RefuseCatalog,
    MissingAgent,
    OtherMac,
    OtherWorkspace,
    Agents,
    Models,
    Late,
    Queue,
    QueueCommand,
    Retry,
    Decline,
    DeclinePrompt,
    Refused,
    Leave,
    Explicit,
    Unchosen,
    SameAgent,
    Mismatch,
    Programs(bool),
    WithoutOpus,
}
#[derive(Debug)]
pub(super) struct StartPeer {
    order: Order,
    creates: Vec<Value>,
    prompts: Vec<Value>,
    uploads: usize,
}
impl StartPeer {
    pub(super) fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint =
            json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let address = json!({"machineId":WORKSPACE,"sessionId":SECOND,"attachmentGeneration":1});
        Some(match name {
            "session_list" if matches!(self.order, Order::Picker(_) | Order::Projects(_)) => {
                picker_commands::list(self.order, endpoint)
            }
            "session_list" if self.order == Order::Programs(true) => home_enter::two_macs(endpoint),
            "session_list" if self.order == Order::Gone => {
                json!({"sessions":[],"machines":[],"workspaces":[]})
            }
            "session_capabilities" if self.order == Order::RefuseCatalog => {
                json!({"kind":"refused"})
            }
            "session_list" => {
                let mut sessions=[FIRST,SECOND].map(|id|json!({"sessionId":id,"machineId":WORKSPACE,"workspaceId":WORKSPACE,"title":id,"endpoint":endpoint}));
                if self.order == Order::OtherMac {
                    sessions[1]["machineId"] = OTHER.into();
                    sessions[1]["machineLabel"] = "Studio".into();
                }
                if self.order == Order::OtherWorkspace {
                    sessions[1]["workspaceId"] = OTHER.into();
                }
                if self.order == Order::LateSuccess && self.creates.is_empty() {
                    json!({"sessions":[sessions[0]]})
                } else {
                    json!({"sessions":sessions})
                }
            }
            "session_capabilities" => {
                let first = args["target"]["sessionId"] == FIRST;
                let (agent, model) = if !first && matches!(self.order, Order::Programs(_)) {
                    let created = self.creates.last()?;
                    (
                        created["agentProgram"].as_str()?,
                        created["model"].as_str()?,
                    )
                } else if first {
                    (
                        if self.order == Order::SameAgent {
                            "claude"
                        } else {
                            "codex"
                        },
                        "previous",
                    )
                } else {
                    (
                        "claude",
                        if self.order == Order::Explicit {
                            "opus"
                        } else {
                            "sonnet"
                        },
                    )
                };
                let mut current = json!({"model":model});
                let mut modes = json!([]);
                if !first && matches!(self.order, Order::CarryAgent | Order::MissingAgent) {
                    current["mode"] = "plan".into();
                    modes = json!([{"id":"plan","name":"Plan"}]);
                }
                if self.order == Order::CycleAgent {
                    current["mode"] = "plan".into();
                    modes = json!([{"id":"code","name":"Code"},{"id":"plan","name":"Plan"},{"id":"ask","name":"Ask"}]);
                }
                json!({"agentProgram":agent,"state":"loaded","workingDirectory":"/demo","current":current,
                    "models":[{"id":model,"name":model,"efforts":[]}],"modes":modes,"skills":[],"commands":[],
                    "attachments":{"mediaTypes":["image/png"],"maxBytes":100,"maxCount":5,"measured":true},
                    "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})
            }
            "session_start_options" if self.order == Order::Refused => json!({"kind":"refused"}),
            "session_start_options" => {
                let mut agents = vec![
                    json!({"agentProgram":"claude","endpoint":endpoint,"modes":[],
                    "models":[{"id":"sonnet","name":"Sonnet","efforts":[]},{"id":"opus","name":"Opus","efforts":[]},{"id":"previous","name":"Previous","efforts":[]}],"catalogue":"lastSeen"}),
                ];
                if self.order == Order::WithoutOpus {
                    agents[0]["models"] = json!([{"id":"sonnet","name":"Sonnet","efforts":[]}]);
                }
                if matches!(self.order, Order::Explicit | Order::Decline) {
                    agents[0]["modes"] = json!([{"id":"code","name":"Code"},{"id":"plan","name":"Plan"},{"id":"bypassPermissions","name":"Bypass Permissions"}]);
                    agents[0]["models"][1]["efforts"] = json!(["low", "high"]);
                }
                if self.order == Order::CarryAgent {
                    agents[0]["modes"] = json!([{"id":"code","name":"Code"},{"id":"auto","name":"Auto"},{"id":"plan","name":"Plan"}]);
                    agents.push(json!({"agentProgram":"antigravity","endpoint":endpoint,"modes":[{"id":"plan","name":"Plan"}],"models":[],"catalogue":"lastSeen"}));
                }
                if self.order == Order::CycleAgent {
                    agents[0]["modes"] = json!([{"id":"code","name":"Code"},{"id":"plan","name":"Plan"},{"id":"ask","name":"Ask"}]);
                }
                if matches!(self.order, Order::Programs(_)) {
                    agents.push(json!({"agentProgram":"antigravity","endpoint":endpoint,"modes":[],
                        "models":[{"id":"gemini","name":"Gemini","efforts":[]}],"catalogue":"lastSeen"}));
                }
                if self.order == Order::Mismatch {
                    agents.push(json!({"agentProgram":"cursor","endpoint":endpoint,"modes":[],"models":[{"id":"cursor-pick","name":"Cursor pick","efforts":[]}],"catalogue":"lastSeen"}));
                }
                picker_commands::project_choice::start_options(self.order, agents)
            }
            "session_create" => {
                self.creates.push(args.clone());
                if self.creates.len() == 1 {
                    match self.order {
                        Order::Retry => return Some(json!({"status":"notKnown"})),
                        Order::Decline => {
                            return Some(
                                json!({"status":"refused","reason":"creatorNotAllowed","detail":"Refused"}),
                            );
                        }
                        _ => {}
                    }
                }
                json!({"status":"created","target":{"endpoint":endpoint,"sessionId":SECOND},"centralSessionId":args["operationId"],"providerEndpoint":endpoint})
            }
            "session_attachment_begin" => {
                self.uploads += 1;
                json!({"kind":"staging","stageId":WORKSPACE,"address":address,"receivedBytes":0,"expiresAtMs":600000})
            }
            "session_attachment_append" => {
                assert_eq!(args["piece"], "YWJj");
                json!({"kind":"staging","stageId":WORKSPACE,"address":address,"receivedBytes":4,"expiresAtMs":600000})
            }
            "session_attachment_cancel" if self.order == Order::LateRetry => {
                json!({"kind":"cancelled","address":address,"stageId":WORKSPACE})
            }
            "session_attachment_finalize"
                if self.order == Order::LateRetry && self.uploads == 1 =>
            {
                json!({"kind":"refused"})
            }
            "session_attachment_finalize" => {
                json!({"kind":"attachmentStored","attachmentId":WORKSPACE,"bytes":3,"expiresAtMs":600000})
            }
            "session_command_submit" => {
                self.prompts.push(args.clone());
                if self.order == Order::DeclinePrompt {
                    return Some(
                        json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"notAdmitted"}}),
                    );
                }
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}})
            }
            "session_settings_change" => panic!("unexpected settings change after start"),
            _ => return None,
        })
    }
}
struct Arrived(u8);
struct DelayedLists {
    home: bool,
    client: Arc<SwitchboardTransport>,
    released: watch::Receiver<u8>,
    proxy: AppProxy,
}
impl Transport for DelayedLists {
    fn route(&self, url: Url) -> Url {
        self.client.route(url)
    }
    fn endpoint(&self, url: Url, auth: Option<&Auth>) -> (Url, Option<Auth>) {
        self.client.endpoint(url, auth)
    }
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        let part = match request.url.path() {
            "/api/agent" => AGENTS,
            "/api/model" => MODELS,
            _ => return self.client.send(request),
        };
        Box::pin(async move {
            let reply = self.client.send(request).await?;
            if self.client.home_is_current() == self.home {
                let mut released = self.released.clone();
                let _ = self.proxy.send(Arrived(part));
                released
                    .wait_for(|mask| *mask & part != 0)
                    .await
                    .map_err(|_| "test ended".to_string())?;
            }
            Ok(reply)
        })
    }
}

fn editor_state(ui: &opencode_tui::Tui) -> Option<(String, u32)> {
    ui.textarea
        .borrow()
        .as_ref()
        .map(|area| (area.text(), area.cursor_offset()))
}

#[path = "home_enter_test.rs"]
mod home_enter;
use home_enter::choose_model;

fn exercise(order: Order, early: bool) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(Mutex::new(TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order,
            creates: vec![],
            prompts: vec![],
            uploads: 0,
        }),
        ..Default::default()
    }));
    let server = runtime.spawn(serve_tabs(relay, calls.clone()));
    let (mux, driver) = Fd3MuxClient::new(stream);
    let clock = Arc::new(ManualLinkClock::new());
    let transport = Arc::new(
        SwitchboardTransport::new(
            Arc::new(Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)))),
            clock.clone(),
            Arc::new(|| uuid::Uuid::now_v7().to_string()),
            Default::default(),
        )
        .unwrap()
        .with_attachment_digest(opencode_util::hash::sha256_hex),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    assert!(runtime.block_on(transport.refresh_sessions()));
    assert!(runtime.block_on(transport.open_session(FIRST)));
    let initial = if !early {
        BOTH
    } else {
        match order {
            Order::Agents => AGENTS,
            Order::Models => MODELS,
            Order::Explicit | Order::Mismatch => BOTH,
            _ => 0,
        }
    };
    let (release, released) = watch::channel(initial);
    let adapter = Arc::new(DelayedLists {
        home: true,
        client: transport.clone(),
        released,
        proxy: app.proxy(),
    });
    let adapter: Arc<dyn Transport> = if matches!(order, Order::LateEvents | Order::LateRetry) {
        Arc::new(late_events::AfterSubmission::new(adapter))
    } else {
        adapter
    };
    let expired = Rc::new(Cell::new(false));
    let watchdog = expired.clone();
    app.set_timeout(super::WATCHDOG, move |cx| {
        eprintln!("last screen {}", cx.app().capture().unwrap().text());
        watchdog.set(true);
        cx.quit();
    });
    let arrived = Rc::new(Cell::new(0));
    let reads = arrived.clone();
    app.on_message(move |cx, msg: &Arrived| {
        reads.set(reads.get() | msg.0);
        cx.app().request_redraw();
    });
    let resume = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let reported = calls.clone();
    let mounted = move |tui: &Rc<opencode_tui::Tui>| {
        let window = tui.weak();
        let mut phase = 0;
        let leave_settled = Rc::new(Cell::new(false));
        tui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            let home = matches!(&*ui.route(), Route::Home);
            let draft = editor_state(&ui);
            let claude = ui
                .local
                .agent()
                .is_some_and(|a| a.id.as_str() == "Claude · Auto");
            let models = ui.local.models(|ms| ms.iter().any(|m| m.id == "opus"))
                && (order != Order::Mismatch || ui.local.provider("cursor").is_some());
            if phase == 1
                && home
                && arrived.get() == BOTH
                && early
                && matches!(order, Order::Agents | Order::Models)
            {
                // The first usable answer must belong to the folder on screen,
                // even while the peer is holding the other list.
                assert_eq!(
                    opencode_tui::features::location::active(&ui).directory,
                    "/demo",
                    "{order:?}: wrong Home folder during partial load"
                );
            }
            match phase {
                0 if screen.contains("Transcript ses_one")
                    && ui.local.current().is_some_and(|m| m.model_id == "previous") =>
                {
                    let file = json!({"uri":"data:image/png;base64,YWJj","name":"shot.png",
                        "mention":{"start":0,"end":9,"text":"[Image 1]"}});
                    ui.prompt.drafts.save(
                        None,
                        Draft {
                            prompt: json!({"text":TEXT,"files":[file],"mode":"normal"}),
                            cursor: 12,
                        },
                    );
                    cx.app().defer(|cx| {
                        for key in ["ctrl+x", "n"] {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                        }
                    });
                }
                1 if home
                    && arrived.get() == BOTH
                    && draft.as_ref().is_some_and(|(text, _)| text == TEXT)
                    && (order == Order::Refused
                        || ((initial & AGENTS == 0 || claude)
                            && (initial & MODELS == 0 || models))) =>
                {
                    let release = release.clone();
                    let calls = reported.clone();
                    let settled = leave_settled.clone();
                    cx.app().defer(move |cx| {
                        choose_model(&ui, order);
                        if early {
                            release.send_replace(0);
                        }
                        let count = if early { 2 } else { 1 };
                        for _ in 0..count {
                            if order == Order::QueueCommand {
                                ui.keymap.dispatch("prompt.queue", None);
                            } else {
                                if order == Order::Queue {
                                    cx.app().dispatch(Event::Key(
                                        KeyEvent::from_shortcut("ctrl+x").unwrap(),
                                    ));
                                }
                                cx.app().dispatch(Event::Key(
                                    KeyEvent::from_shortcut("enter").unwrap(),
                                ));
                            }
                            if early {
                                assert!(
                                    matches!(&*ui.route(), Route::Home),
                                    "submitted with a partial list: {order:?}"
                                );
                                assert_eq!(editor_state(&ui), draft);
                                assert!(
                                    calls
                                        .lock()
                                        .unwrap()
                                        .home
                                        .as_ref()
                                        .unwrap()
                                        .creates
                                        .is_empty()
                                );
                            }
                        }
                        if order == Order::Leave {
                            let location = opencode_tui::features::location::active(&ui);
                            let reads = opencode_tui::prompt::metadata::sync(&ui.data, &location);
                            ui.show_session(FIRST.into());
                            ui.app.spawn(
                                async move {
                                    for read in reads {
                                        let _ = read.await;
                                    }
                                },
                                move |cx, ()| {
                                    settled.set(true);
                                    cx.app().request_redraw();
                                },
                            );
                        }
                        release.send_replace(BOTH);
                    });
                }
                2 if order == Order::Leave
                    && leave_settled.get()
                    && screen.contains("Transcript ses_one") =>
                {
                    cx.quit()
                }
                2 if order == Order::Mismatch
                    && screen.contains("This model is Cursor's. Choose Cursor first.") =>
                {
                    assert_eq!(draft.as_ref().map(|(text, _)| text.as_str()), Some(TEXT));
                    cx.quit();
                }
                2 if order == Order::Refused && screen.contains("Only the owner") => {
                    assert_eq!(draft, Some((TEXT.into(), 12)));
                    cx.quit();
                }
                2 if order == Order::LateRetry
                    && home
                    && screen.contains("Not sent")
                    && draft.as_ref().is_some_and(|(text, _)| text == TEXT) =>
                {
                    cx.app().defer(|cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                    });
                }
                2 | 3
                    if matches!(&*ui.route(), Route::Session { id } if id.as_str() == SECOND)
                        && screen.contains("Transcript ses_two") =>
                {
                    cx.quit()
                }
                2 if ui.toasts.current().is_some_and(|toast| {
                    toast.message.contains("Choose ") || toast.message.contains("didn't answer")
                }) =>
                {
                    panic!(
                        "unexpected refusal: {:?}",
                        ui.toasts.current().unwrap().message
                    );
                }
                _ => return,
            }
            phase += 1;
        });
    };
    run_with_adapter(
        &app,
        transport,
        clock,
        Route::Session { id: FIRST.into() },
        resume,
        adapter,
        mounted,
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    let calls = calls.lock().unwrap();
    let peer = calls.home.as_ref().unwrap();
    let sent = usize::from(!matches!(
        order,
        Order::Leave | Order::Refused | Order::Mismatch
    ));
    assert_eq!(peer.creates.len(), sent);
    assert_eq!(peer.uploads, sent + usize::from(order == Order::LateRetry));
    assert_eq!(peer.prompts.len(), sent);
    assert!(
        !expired.get(),
        "{order:?}: {} creates, {} uploads, {} submits",
        peer.creates.len(),
        peer.uploads,
        peer.prompts.len()
    );
    if sent == 1 {
        let args = &peer.creates[0];
        assert_eq!(args["agentProgram"], "claude");
        assert_eq!(args["workingDirectory"], "/demo");
        assert_eq!(
            args["model"],
            if order == Order::Explicit {
                json!("opus")
            } else {
                Value::Null
            }
        );
        assert_eq!(peer.prompts[0]["target"]["sessionId"], SECOND);
        assert_eq!(peer.prompts[0]["request"]["action"]["kind"], "autoPrompt");
        assert!(
            peer.prompts[0]["request"]["action"]["parts"][0]["text"]
                .as_str()
                .unwrap()
                .contains("describe")
        );
        assert_eq!(
            peer.prompts[0]["request"]["action"]["parts"][1]["attachmentId"],
            WORKSPACE
        );
    }
}

// Exercise the same cases with keys first and lists first.
macro_rules! cases {
    ($($name:ident => $case:ident;)*) => {
        $(
            #[test]
            fn $name() {
                exercise(Order::$case, true);
            }
        )*

        mod lists_first {
            use super::*;

            $(
                #[test]
                fn $name() {
                    exercise(Order::$case, false);
                }
            )*
        }
    };
}
cases! {
    agents_first => Agents;
    models_first => Models;
    both_after_enter => Late;
    refused_lists_keep_the_draft => Refused;
    leaving_drops_the_held_enter => Leave;
    an_explicit_home_model_survives_refresh => Explicit;
    no_choice_omits_the_model => Unchosen;
    previous_session_model_is_not_a_home_choice => SameAgent;
    explicit_incompatible_choice_is_refused => Mismatch;
    queue_shortcut_starts_a_normal_prompt => Queue;
    queue_command_starts_a_normal_prompt => QueueCommand;
}

#[path = "late_events_test.rs"]
mod late_events;

#[path = "session_lists_test.rs"]
mod session_lists;

#[path = "home_handover_test.rs"]
pub(super) mod handover;
#[path = "held_prompt_test.rs"]
mod held_prompt;
#[path = "home_navigation_test.rs"]
mod home_navigation;
#[path = "picker_commands_test.rs"]
mod picker_commands;
#[path = "start_retry_test.rs"]
mod start_retry;
#[path = "writing_editor_test.rs"]
mod writing_editor;
