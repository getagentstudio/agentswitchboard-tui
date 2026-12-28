use super::mount_with_transport;
use adapter_api::{
    client::Auth,
    memory::{Memory, Route as MemoryRoute},
    transport::{BoxFuture, Request, Response, Transport},
};
use agstui_switchboard_plugin::{
    PluginHandle, ScreenSnapshot, SwitchboardPluginState, with_bound_state,
};
use opencode_tui::{Route, Tui, dialogs::settings, terminal::pane::Pane};
use opentui::{App, widget::Container};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    net::TcpListener,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use url::Url;

#[path = "shell_bindings_test.rs"]
mod shell_bindings;

const WATCHDOG: Duration = Duration::from_secs(5);

#[test]
fn mounted_switchboard_owns_btw_without_the_builtin() {
    observe_mounted_shell(|_, tui| {
        let active = |name: &str| {
            tui.plugins
                .entries()
                .iter()
                .any(|e| e.id == name && e.status == opencode_plugin::Status::Active)
        };
        assert!(active(agstui_switchboard_plugin::PLUGIN_ID));
        assert!(!active("opencode.btw"));
        String::new()
    });
}

struct LoopbackTransport {
    base: Url,
    http: Memory,
}

impl Transport for LoopbackTransport {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, String>> {
        self.http.send(request)
    }

    fn endpoint(&self, _: Url, _: Option<&Auth>) -> (Url, Option<Auth>) {
        (self.base.clone(), None)
    }

    // PTY attachment uses route() on the prepared WebSocket URL, unlike client MCP.
    fn route(&self, mut url: Url) -> Url {
        url.set_host(self.base.host_str()).unwrap();
        url.set_port(self.base.port()).unwrap();
        url
    }
}

fn pty_routes() -> Memory {
    let info = json!({
        "id": "pty-1", "title": "Terminal", "command": "/bin/sh", "args": [], "cwd": "/",
        "status": "running", "pid": 42, "sessionID": "ses_a", "foregroundProcess": null,
        "size": {"cols": 80, "rows": 24}, "output": {"head": 0, "tail": 0}
    });
    Memory::new(vec![
        MemoryRoute::json(
            "GET",
            "/api/experimental/persistent-pty/pty-1/snapshot",
            200,
            &json!({"data": {"info": info, "text": "", "checkpoint": "", "cursor": {"x": 0, "y": 0}}}),
        ),
        MemoryRoute::json(
            "POST",
            "/api/experimental/persistent-pty/pty-1/connect-token",
            200,
            &json!({"data": {"ticket": "fixture", "expires_in": 30}}),
        ),
    ])
}

fn observe_mounted_shell(exercise: impl FnOnce(&App, &Tui) -> String) -> String {
    // App::run tears down an app-owned runtime before the listener can join.
    // Let the shell borrow the test's runtime through the final accept check.
    crate::shell_schedule::one_worker!();
    let runtime = tokio::runtime::Handle::current();
    let app = crate::shell_schedule::default_app();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let transport = Arc::new(LoopbackTransport {
        base: format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap(),
        http: pty_routes(),
    });
    let accepted = AtomicBool::new(false);
    let proxy = app.proxy();
    let observation = thread::scope(|scope| {
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        scope.spawn(|| {
            runtime.block_on(async {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                tokio::select! {
                    biased;
                    connection = listener.accept() => {
                        accepted.store(true, Ordering::SeqCst);
                        drop(connection.unwrap());
                        let _ = proxy.quit();
                    }
                    _ = stopped => {}
                }
            });
        });
        let handle =
            PluginHandle::new(SwitchboardPluginState::new(ScreenSnapshot::default, |_| {}));
        let result = with_bound_state(handle, || {
            let tui = mount_with_transport(&app, transport, Route::Home).unwrap();
            let result = exercise(&app, &tui);
            tui.plugins.deactivate_all();
            result
        });
        drop(stop);
        result
    });
    assert!(
        !accepted.load(Ordering::SeqCst),
        "mounted shell dialed loopback: {observation}"
    );
    observation
}

struct McpFailures(mpsc::Sender<String>);

impl log::Log for McpFailures {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() == log::Level::Debug
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            if message.contains("client MCP connection failed:") {
                let _ = self.0.send(message);
            }
        }
    }

    fn flush(&self) {}
}

#[test]
fn mounted_client_mcp_refuses_without_dialing() {
    let (sender, failures) = mpsc::channel();
    log::set_boxed_logger(Box::new(McpFailures(sender))).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let failure = observe_mounted_shell(|_, tui| {
        settings::update(tui, |value| {
            settings::set_path(value, &["experimental", "client-mcp"], json!(true));
        });
        failures
            .recv_timeout(WATCHDOG)
            .expect("missing mounted client MCP result")
    });
    assert!(failure.contains("client MCP disabled"), "{failure}");
}

#[test]
fn mounted_terminal_refuses_without_dialing() {
    let failure = observe_mounted_shell(|app, tui| {
        let pane = Pane::new(tui, "pty-1");
        // Only the pane paints here, so any text is its connection result.
        app.root().clear().add(pane.root());
        let rendered = Rc::new(RefCell::new(String::new()));
        let output = rendered.clone();
        app.on_headless_frame(move |cx, frame| {
            let text = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
            if !text.trim().is_empty() {
                output.replace(text.trim().to_owned());
                cx.quit();
            }
        });
        let timed_out = Rc::new(Cell::new(false));
        let expired = timed_out.clone();
        app.set_timeout(WATCHDOG, move |cx| {
            expired.set(true);
            cx.quit();
        });
        app.clone().run().unwrap();
        pane.dispose();
        assert!(
            !timed_out.get(),
            "no mounted PTY result before watchdog timeout"
        );
        rendered.take()
    });
    assert!(failure.contains("remote PTY disabled"), "{failure}");
}

const FIRST: &str = "ses_one";
const SECOND: &str = "ses_two";

#[path = "home_lists_test.rs"]
mod home_lists;

#[path = "side_chat_shell_test.rs"]
mod side_chat_shell;

type ReplyGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[derive(Default, Debug)]
struct TabCalls {
    central_down: bool,
    fork_history: Option<tab_relay::ForkAnswer>,
    outage: Option<central_outage::Peer>,
    oversized_newest: bool,
    question_reads: Option<usize>,
    question_fields: Option<serde_json::Value>,
    answers: Vec<serde_json::Value>,
    activity: Option<background_tabs::ActivityScript>,
    fork_unknown: bool,
    child_hidden: bool,
    home: Option<home_lists::StartPeer>,
    hold_create: Option<ReplyGate>,
    hold_fork: Option<ReplyGate>,
    action_targets: Vec<String>,
    hold_options: Option<ReplyGate>,
    hold_focus: Option<ReplyGate>,
    hold_reopen_page: Option<ReplyGate>,
    no_approvals: bool,
    refuse_reopen: bool,
    closed: bool,
    external_close: bool,
    answer_due: bool,
    reopened: bool,
    lost_question: Option<String>,
    status_asked: usize,
    actions: Vec<serde_json::Value>,
    focus: Vec<String>,
    observations: Vec<String>,
    pages: Vec<String>,
    attempts: Vec<String>,
}

fn tab_response(rpc: &serde_json::Value, calls: &mut TabCalls) -> String {
    let args = &rpc["params"]["arguments"];
    let session = || args["target"]["sessionId"].as_str().unwrap();
    let name = rpc["params"]["name"].as_str().unwrap();
    if let Some(reply) = calls.outage.as_mut().and_then(|peer| peer.reply(name, rpc)) {
        if name == "events_observe" {
            calls.observations.push(session().into());
        }
        return reply;
    }
    if let Some(reply) = home_lists::handover::reply(calls, name, args) {
        return tab_json(rpc, reply);
    }
    if let Some(reply) = calls.home.as_mut().and_then(|peer| peer.reply(name, args)) {
        return tab_json(rpc, reply);
    }
    let result = match name {
        "session_capabilities" => json!({
            "agentProgram":"codex", "state":"loaded","current":{},
            "models":[], "modes":[], "skills":[{"name":"echo-tag","description":"Repeat a tag"},{"name":"compact","description":"Compact"}],
            "commands":[{"name":"diff","description":"Compare drafts"},{"name":"auto-mode-setup","description":"Use echo"},{"name":"compact","description":"Compact"}],
            "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
            "can":{"changeSettings":{"no":"noCatalogue"},"attach":{"no":"agentCannot"},
                   "findFiles":{"no":"agentCannot"},"fork":{"yes":true},"compact":{"yes":true}}
        }),
        "session_activity" => {
            if args["targets"][0]["sessionId"] == SECOND {
                return tab_json(
                    rpc,
                    json!({"rows":[{"target":args["targets"][0],"activity":{"state":"idle"}}]}),
                );
            }
            let state = calls.activity.as_mut().unwrap().sample();
            assert_eq!(args["targets"][0]["sessionId"], FIRST);
            json!({"rows":[{"target":args["targets"][0],"activity":state}]})
        }
        "session_list" => {
            let sessions = [FIRST,SECOND].map(|id|json!({
                "sessionId": id,"machineId":"desktop","title":id,
                "endpoint":{"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"}
            }));
            let mut list = json!({"partial":false,"sessions":sessions});
            if calls.activity.is_some() || calls.outage.is_some() {
                list["machines"] = json!([{"machineId":"desktop","endpoints":[sessions[0]["endpoint"]],"thisMac":true,"reachable":true}]);
            }
            if calls.child_hidden {
                list["sessions"] = json!([sessions[0]]);
            }
            list
        }
        "session_command_status" if calls.lost_question.is_some() => {
            assert_eq!(session(), SECOND);
            assert_eq!(args["commandId"], calls.lost_question.as_deref().unwrap());
            calls.status_asked += 1;
            json!({"commandId":args["commandId"],"outcome":{"kind":"notAdmitted"}})
        }
        "session_command_submit" if calls.no_approvals => {
            let request = &args["request"];
            let action = &request["action"];
            calls.action_targets.push(session().into());
            calls.actions.push(action.clone());
            if calls.outage.is_some() && action["kind"] == "autoPrompt" {
                calls.answer_due = true;
            }
            if calls.fork_unknown && action["kind"] == "forkSession" {
                return tab_json(
                    rpc,
                    json!({"commandId":request["requestId"],"outcome":{"kind":"unknownCommand"}}),
                );
            }
            if action["kind"] == "autoPrompt" && calls.lost_question.is_some() {
                calls.lost_question = Some(request["requestId"].as_str().unwrap().to_owned());
                return tab_json(
                    rpc,
                    json!({"commandId":request["requestId"],"outcome":{"kind":"cannotTellYet"}}),
                );
            }
            let ending = match action["kind"].as_str().unwrap() {
                "archiveSession" => json!({"kind":"archived","eventNumber":4}),
                "closeSession" => {
                    calls.closed = true;
                    json!({"kind":"closed","eventNumber":1})
                }
                "autoPrompt" if calls.external_close || calls.closed => {
                    calls.external_close = false;
                    calls.closed = true;
                    json!({"kind":"refused","reason":"sessionClosed"})
                }
                "autoPrompt" if calls.reopened => {
                    calls.answer_due = true;
                    json!({"kind":"received"})
                }
                "reopenSession" if calls.refuse_reopen => {
                    json!({"kind":"refused","reason":"turnEnded"})
                }
                "reopenSession" => {
                    assert!(calls.closed);
                    calls.closed = false;
                    calls.reopened = true;
                    json!({"kind":"reopened","eventNumber":2})
                }
                "forkSession" => json!({"kind":"forked","child":{"sessionId":SECOND}}),
                "renameSession" => json!({"kind":"renamed","title":action["title"]}),
                "autoPrompt" => json!({"kind":"received"}),
                other => panic!("unexpected command {other}"),
            };
            json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":2},
                "routerReply":{"kind":"answered","ending":ending}})
        }
        "session_focus" => {
            calls.focus.push(session().into());
            json!({"accepted":true,"currentSwitchNumber":args["switchNumber"]})
        }
        "session_read_page" => {
            calls.pages.push(session().into());
            if calls.oversized_newest {
                return tab_json(
                    rpc,
                    json!({"kind":"messageTooLarge","target":args["target"],"neededBytes":550000,"limitBytes":409600}),
                );
            }
            let text = format!("Transcript {}", session());
            let item = json!({"id":"m1","order":"1","firstSeenAtMs":10,
                "body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}}});
            json!({"kind":"ok","target":args["target"],"page":{
                "asOf":{"kind":"savedHistory","historyId":"book","event":"1"},"pinId":"pin",
                "messages":[{"items":[item]}],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}})
        }
        "session_approvals_list" if calls.question_reads.is_some() => {
            *calls.question_reads.as_mut().unwrap() += 1;
            json!({"status":"ready","items":[{"kind":"providerQuestion","requestId":"question","prompt":"Which release?",
            "fields":calls.question_fields.clone().unwrap_or_else(||json!([{"kind":"text","fieldId":1,"label":"Release name","required":true}]))}]})
        }
        "session_approvals_list" if calls.no_approvals => json!({"status":"ready","items":[]}),
        "session_approvals_list" => json!({"status":"ready","items":[
            {"kind":"providerApproval","requestId":session(),"title":format!("Approve {}",session()),
             "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]}
        ]}),
        "approval_decide" => {
            calls.answers.push(args.clone());
            calls
                .attempts
                .push(args["operationId"].as_str().unwrap().into());
            return "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n".into();
        }
        "events_observe" if calls.closed => {
            json!({"mcpResult":"error","kind":"unavailable","message":"chat closed"})
        }
        "events_observe" => {
            calls.observations.push(session().into());
            let event =
                "event: snapshotEnd\ndata: {\"cursor\":{\"epoch\":\"9\",\"sequence\":\"1\"}}\n\n";
            return format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n",
                event.len()
            );
        }
        unexpected => panic!("unexpected tab RPC {unexpected}"),
    };
    tab_json(rpc, result)
}

fn tab_json(rpc: &serde_json::Value, result: serde_json::Value) -> String {
    let body=json!({"jsonrpc":"2.0","id":rpc["id"],"result":{"content":[{"type":"text","text":result.to_string()}],"structuredContent":result,"isError":false}}).to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[path = "tab_relay_test.rs"]
mod tab_relay;
use tab_relay::serve_tabs;

#[test]
fn mounted_native_tab_return_refocuses_cached_transcript_and_requests() {
    use super::{ShutdownGuard, SwitchboardTransport, run_shell};
    use agentstudio_test_support::ManualLinkClock;
    use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
    use opentui::input::{Event, KeyEvent};

    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(std::sync::Mutex::new(TabCalls::default()));
    let server = runtime.spawn(serve_tabs(relay, calls.clone()));
    let (mux, driver) = Fd3MuxClient::new(stream);

    let backend = Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)));
    let clock = Arc::new(ManualLinkClock::new());
    let transport = Arc::new(
        SwitchboardTransport::new(
            Arc::new(backend),
            clock.clone(),
            Arc::new(|| uuid::Uuid::now_v7().to_string()),
            Default::default(),
        )
        .unwrap(),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    assert!(runtime.block_on(transport.refresh_sessions()));
    assert!(runtime.block_on(transport.open_session(FIRST)));
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let evidence = calls.clone();
    let client = transport.clone();
    let route = Route::Session { id: FIRST.into() };
    app.set_timeout(WATCHDOG, |cx| {
        let frame = cx.app().capture().unwrap();
        for y in 0..frame.height {
            eprintln!("{}", frame.row(y));
        }
        cx.quit();
    });
    let resume = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    run_shell(
        &app,
        transport.clone(),
        clock.clone(),
        route,
        resume,
        &guard,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let text = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                assert!(
                    !text.contains("UnexpectedStatus: 409"),
                    "foreground tab read failed in phase {phase}"
                );
                match phase {
                    0 if text.contains("Transcript ses_one") => {
                        shell_bindings::assert_no_switchboard_shortcuts(&tui);
                        phase = 1;
                        cx.app().defer(move |_| tui.show_session(SECOND.into()));
                    }
                    1 if text.contains("Transcript ses_two") => {
                        assert!(tui.data.read(|s| s.messages_read(&FIRST.into())));
                        phase = 2;
                        cx.app().defer(move |_| tui.show_session(FIRST.into()));
                    }
                    2 if text.contains("Transcript ses_one")
                        && text.contains("Review requests")
                        && evidence.lock().unwrap().focus == [FIRST, SECOND, FIRST] =>
                    {
                        phase = 3;
                        let transport = client.clone();
                        cx.app().spawn(
                            async move {
                                let mut statuses = vec![];
                                for path in ["session/ses_two", "session/ses_one/message"] {
                                    let request = Request {
                                        url: Url::parse(&format!(
                                            "http://switchboard.invalid/api/{path}"
                                        ))
                                        .unwrap(),
                                        method: "GET",
                                        headers: vec![],
                                        body: None,
                                    };
                                    statuses.push(transport.send(request).await.unwrap().status);
                                }
                                statuses
                            },
                            move |cx, statuses| {
                                assert_eq!(statuses, [200, 200]);
                                crate::shell_schedule::tap_word(cx.app(), "Review requests");
                            },
                        );
                    }
                    3 if text.contains("Approval 1/1") && text.contains("Approve ses_one") => {
                        assert!(!text.contains("Approve ses_two"));
                        clock.advance(std::time::Duration::from_millis(700));
                        phase = 4;
                        cx.app().defer(|cx| {
                            for key in ["down", "enter"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    4 if text.contains("Approval decision could not be submitted")
                        && text.contains("Retry decision") =>
                    {
                        phase = 5;
                        cx.app().defer(|cx| {
                            for key in ["down", "enter"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    5 if evidence.lock().unwrap().attempts.len() == 2
                        && text.contains("Retry decision") =>
                    {
                        done.set(true);
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    )
    .unwrap();
    guard.stop(&runtime).unwrap();
    server.abort();
    let calls = calls.lock().unwrap();
    assert!(finished.get(), "{calls:?}");
    assert_eq!(calls.attempts.len(), 2);
    assert_eq!(calls.attempts[0], calls.attempts[1]);
    assert_eq!(calls.focus, [FIRST, SECOND, FIRST]);
    assert_eq!(calls.observations, [FIRST, SECOND, FIRST]);
    transport.with_driving_core(|c| assert_eq!(c.active_focus().unwrap().session_id, FIRST));
}

#[test]
fn rewritten_start_notices_still_guard_a_restored_draft() {
    observe_mounted_shell(|_, ui| {
        assert!(ui.prompt.drafts.take(None).is_none());
        ui.toasts.error("start");
        for title in ["Not known yet", "Not started", "Not sent", "Other"] {
            let toast = ui.toasts.current().unwrap().title(title);
            ui.toasts.show(toast);
            assert_eq!(
                crate::attachment_editor::returning_draft(ui),
                title != "Other",
                "{title}"
            );
        }
        String::new()
    });
}

#[path = "background_tabs_test.rs"]
mod background_tabs;

#[path = "dialog_input_test.rs"]
mod dialog_input;

#[path = "central_outage_test.rs"]
mod central_outage;
