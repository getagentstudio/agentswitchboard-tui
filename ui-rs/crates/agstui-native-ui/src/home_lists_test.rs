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
const TEXT: &str = "[Image 1] describe";
const AGENTS: u8 = 1;
const MODELS: u8 = 2;
const BOTH: u8 = AGENTS | MODELS;
#[derive(Clone, Copy, Debug, PartialEq)]
enum Order {
    Agents,
    Models,
    Late,
    Refused,
    Leave,
    Explicit,
    Unchosen,
    SameAgent,
    Mismatch,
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
            "session_list" => {
                json!({"sessions":([FIRST,SECOND].map(|id|json!({"sessionId":id,"machineId":WORKSPACE,"workspaceId":WORKSPACE,"title":id,"endpoint":endpoint})))})
            }
            "session_capabilities" => {
                let first = args["target"]["sessionId"] == FIRST;
                let (agent, model) = if first {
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
                json!({"agentProgram":agent,"state":"loaded","workingDirectory":"/demo","current":{"model":model},
                    "models":[{"id":model,"name":model,"efforts":[]}],"modes":[],"skills":[],"commands":[],
                    "attachments":{"mediaTypes":["image/png"],"maxBytes":100,"maxCount":5,"measured":true},
                    "can":{"changeSettings":{"yes":true},"attach":{"yes":true},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})
            }
            "session_start_options" if self.order == Order::Refused => json!({"kind":"refused"}),
            "session_start_options" => {
                let mut agents = vec![
                    json!({"agentProgram":"claude","endpoint":endpoint,"modes":[],
                    "models":[{"id":"sonnet","name":"Sonnet","efforts":[]},{"id":"opus","name":"Opus","efforts":[]},{"id":"previous","name":"Previous","efforts":[]}],"catalogue":"lastSeen"}),
                ];
                if self.order == Order::Mismatch {
                    agents.push(json!({"agentProgram":"cursor","endpoint":endpoint,"modes":[],"models":[{"id":"cursor-pick","name":"Cursor pick","efforts":[]}],"catalogue":"lastSeen"}));
                }
                json!({"agents":agents,"folders":["/demo"],"foldersTruncated":false})
            }
            "session_create" => {
                self.creates.push(args.clone());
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
            "session_attachment_finalize" => {
                json!({"kind":"attachmentStored","attachmentId":WORKSPACE,"bytes":3,"expiresAtMs":600000})
            }
            "session_command_submit" => {
                self.prompts.push(args.clone());
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}})
            }
            "session_settings_change" => panic!("unexpected settings change after start"),
            _ => return None,
        })
    }
}

struct Arrived(u8);
struct DelayedLists {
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
            if self.client.home_is_current() {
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

fn choose_model(ui: &opencode_tui::Tui, order: Order) {
    if order == Order::Mismatch {
        ui.local.set_agent("Claude · Auto");
        let mut choice = ui.local.current().unwrap();
        choice.provider_id = "cursor".into();
        choice.model_id = "cursor-pick".into();
        ui.local.set(&choice, false);
    } else if order == Order::Explicit {
        let mut choice = ui.local.current().unwrap();
        choice.model_id = "opus".into();
        ui.local.set(&choice, false);
    }
}

fn exercise(order: Order) {
    let app = App::headless(Default::default()).unwrap();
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
    let initial = match order {
        Order::Agents => AGENTS,
        Order::Models => MODELS,
        Order::Explicit | Order::Unchosen | Order::SameAgent | Order::Mismatch => BOTH,
        _ => 0,
    };
    let (release, released) = watch::channel(initial);
    let adapter = Arc::new(DelayedLists {
        client: transport.clone(),
        released,
        proxy: app.proxy(),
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
            let models = ui.local.models(|ms| ms.iter().any(|m| m.id == "opus"));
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
                    && (initial & AGENTS == 0 || claude)
                    && (initial & MODELS == 0 || models) =>
                {
                    let release = release.clone();
                    let calls = reported.clone();
                    let settled = leave_settled.clone();
                    cx.app().defer(move |cx| {
                        choose_model(&ui, order);
                        let count = if initial == BOTH { 1 } else { 2 };
                        for _ in 0..count {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                            if initial != BOTH {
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
                2 if matches!(&*ui.route(), Route::Session { id } if id.as_str() == SECOND)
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
    assert_eq!(peer.uploads, sent);
    assert_eq!(peer.prompts.len(), sent);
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

#[test]
fn agents_first() {
    exercise(Order::Agents);
}
#[test]
fn models_first() {
    exercise(Order::Models);
}
#[test]
fn both_after_enter() {
    exercise(Order::Late);
}
#[test]
fn refused_lists_keep_the_draft() {
    exercise(Order::Refused);
}
#[test]
fn leaving_drops_the_held_enter() {
    exercise(Order::Leave);
}
#[test]
fn an_explicit_home_model_survives_refresh() {
    exercise(Order::Explicit);
}

#[test]
fn no_choice_omits_the_model() {
    exercise(Order::Unchosen);
}

#[test]
fn previous_session_model_is_not_a_home_choice() {
    exercise(Order::SameAgent);
}
#[test]
fn explicit_incompatible_choice_is_refused() {
    exercise(Order::Mismatch);
}
