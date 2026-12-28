//! Real composer through the inherited relay. The peer records counts and names only.
use super::list_order::{ListGate, Order};
use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opencode_tui::prompt::draft::Draft;
use opentui::{
    app::App,
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Home,
    HomeRetry,
    HomeClear,
    Send,
    Queue,
    Two,
    Escape,
    CtrlC,
    ImmediateEscape,
    ImmediateCtrlC,
    Refuse,
    Older,
    Lost,
    TooLarge,
    TakeBack,
    ExpiredReturn,
    WrongType,
    CutOff,
}
const SCREENSHOT: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
const CHIP: &str = "[Image 1] describe";
struct Peer {
    case: Case,
    creates: usize,
    returned_to_previous: bool,
    begins: Vec<String>,
    stored: Vec<String>,
    appends: usize,
    submits: usize,
    cancels: usize,
    hold: bool,
    cancel_seen: Option<opentui::app::AppProxy>,
}
impl Peer {
    fn new(case: Case) -> Self {
        Self {
            case,
            creates: 0,
            returned_to_previous: false,
            begins: vec![],
            stored: vec![],
            appends: 0,
            submits: 0,
            cancels: 0,
            hold: false,
            cancel_seen: None,
        }
    }
}
fn stage(session: &str, id: &Value, received: usize) -> Value {
    json!({"kind":"staging","stageId":id,"address":{"machineId":WORKSPACE,"sessionId":session,"attachmentGeneration":1},"receivedBytes":received,"expiresAtMs":600000})
}
fn stored(id: &Value, bytes: usize) -> Value {
    json!({"kind":"attachmentStored","attachmentId":id,"bytes":bytes,"expiresAtMs":600000})
}
impl relay_server::Script for Peer {
    fn queued(&self) -> bool {
        matches!(self.case, Case::TakeBack | Case::ExpiredReturn)
    }
    fn take_hold(&mut self) -> bool {
        std::mem::take(&mut self.hold)
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let session = if self.creates == 2 {
            "ses_second"
        } else if self.creates > 0 {
            "ses_child"
        } else {
            SESSION
        };
        let encoded = if self.creates > 0 { SCREENSHOT } else { "YWJj" };
        let endpoint =
            json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        match name {
            "session_list" if self.case == Case::Home && self.creates == 0 => Some(
                json!({"sessions":[{"sessionId":SESSION,"machineId":"desktop","title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint}],
                "machines":[{"machineId":"desktop","thisMac":false,"reachable":true,"endpoints":[endpoint]}],
                "workspaces":[{"workspaceId":WORKSPACE}]}),
            ),
            "session_list" if self.creates > 0 => Some(
                json!({"sessions":[{"sessionId":SESSION,"machineId":"desktop","title":"Native test","workspaceId":WORKSPACE,"endpoint":endpoint},{"sessionId":session,"machineId":"desktop","title":"Created session","workspaceId":WORKSPACE,"endpoint":endpoint}]}),
            ),
            "session_start_options"
                if matches!(self.case, Case::Home | Case::HomeRetry | Case::HomeClear) =>
            {
                Some(
                    json!({"agents":[{"agentProgram":"claude","endpoint":endpoint,"modes":[],"models":[],"catalogue":"none"}],"folders":["/demo"],"foldersTruncated":false}),
                )
            }
            "session_focus" if self.creates > 0 => {
                self.returned_to_previous |= args["target"]["sessionId"] == SESSION;
                None
            }
            "session_create" => {
                self.creates += 1;
                let created = if self.creates == 2 {
                    "ses_second"
                } else {
                    "ses_child"
                };
                Some(
                    json!({"status":"created","target":{"endpoint":endpoint,"sessionId":created},"centralSessionId":args["operationId"],"providerEndpoint":endpoint}),
                )
            }
            "session_approvals_list" => Some(json!({"status":"ready","items":[]})),
            "session_capabilities" if self.case == Case::Older => {
                Some(json!({"kind":"olderRouter"}))
            }
            "session_capabilities" => {
                let attach = if self.case == Case::Refuse {
                    json!({"no":"agentCannot"})
                } else {
                    json!({"no":"notLoaded"})
                };
                let limit = if self.case == Case::TooLarge {
                    2
                } else {
                    10 * 1024 * 1024
                };
                let (agent, types) = if self.case == Case::Two {
                    ("antigravity", json!(["image/png", "application/pdf"]))
                } else {
                    ("claude", json!(["image/png"]))
                };
                Some(
                    json!({"agentProgram":agent,"state":"notLoaded","workingDirectory":"/demo","current":{},
                    "models":[],"modes":[],"skills":[],"commands":[],
                    "attachments":{"mediaTypes":types,"maxBytes":limit,"maxCount":32,"measured":true},
                    "can":{"changeSettings":{"yes":true},"attach":attach,"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}}),
                )
            }
            "session_attachment_begin" => {
                let id = &args["requestId"];
                let index = self.begins.len();
                assert_eq!(args["target"]["sessionId"], session);
                self.begins.push(id.as_str()?.to_owned());
                assert_eq!(
                    args["name"],
                    if index == 1 && self.case == Case::Two {
                        "paper.pdf"
                    } else {
                        "one.png"
                    }
                );
                assert_eq!(args["encodedLen"], encoded.len());
                assert!(args["sha256Hex"] == opencode_util::hash::sha256_hex(encoded.as_bytes()));
                if self.case == Case::Lost && index > 0 {
                    assert_eq!(self.begins[0], self.begins[1]);
                    return Some(stored(id, 3));
                }
                Some(stage(session, id, 0))
            }
            "session_attachment_append" => {
                self.appends += 1;
                self.hold = matches!(self.case, Case::Escape | Case::CtrlC);
                if self.case == Case::CutOff {
                    return Some(
                        json!({"kind":"cancelled","address":{"machineId":WORKSPACE,"sessionId":SESSION,"attachmentGeneration":1},"stageId":args["stageId"]}),
                    );
                }
                assert!(args["piece"] == encoded);
                Some(stage(session, &args["stageId"], encoded.len()))
            }
            "session_attachment_finalize" => {
                if matches!(self.case, Case::HomeRetry | Case::HomeClear) && self.appends == 1 {
                    return Some(json!({"kind":"refused"}));
                }
                self.stored.push(args["stageId"].as_str()?.into());
                if self.case == Case::Lost {
                    return Some(json!({"kind":"unavailable","reason":"storeUnavailable"}));
                }
                Some(stored(
                    &args["stageId"],
                    if self.creates > 0 { 70 } else { 3 },
                ))
            }
            "session_attachment_cancel" => {
                self.cancels += 1;
                if let Some(proxy) = &self.cancel_seen {
                    let _ = proxy.send(CancelSeen);
                }
                Some(
                    json!({"kind":"cancelled","address":{"machineId":WORKSPACE,"sessionId":SESSION,"attachmentGeneration":1},"stageId":args["stageId"]}),
                )
            }
            "session_command_submit" if self.queued() => {
                self.submits += 1;
                let request = &args["request"];
                assert_eq!(request["action"]["kind"], "pullBackQueued");
                let mut file = json!({"kind":"attachment","attachmentId":WORKSPACE,"name":"one.png","mediaType":"image/png","bytes":3});
                if self.case == Case::ExpiredReturn {
                    file["expiresAtMs"] = json!(0);
                }
                Some(
                    json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":1},
                    "routerReply":{"kind":"answered","ending":{"kind":"queueChanged","change":{"kind":"pulledBack","parts":[
                        {"kind":"text","text":"recovered text"},file
                    ]}}}}),
                )
            }
            "session_command_submit" => {
                self.submits += 1;
                let request = &args["request"];
                assert_eq!(args["target"]["sessionId"], session);
                assert_eq!(
                    request["action"]["kind"],
                    if self.case == Case::Queue {
                        "queuePrompt"
                    } else {
                        "autoPrompt"
                    }
                );
                let parts = request["action"]["parts"].as_array()?;
                assert_eq!(parts.len(), self.stored.len() + 1);
                if self.case == Case::HomeClear {
                    assert_eq!(session, "ses_second");
                    assert_eq!(parts[0]["text"], "fresh");
                } else {
                    assert!(parts[0]["text"].as_str()?.contains("describe"));
                }
                for (file, id) in parts.iter().skip(1).zip(&self.stored) {
                    assert_eq!(file, &json!({"kind":"attachment","attachmentId":id}));
                }
                Some(
                    json!({"commandId":request["requestId"],"outcome":{"kind":"onRecord","receipt":1}}),
                )
            }
            _ => None,
        }
    }
}

struct CancelSeen;
fn run(case: Case, order: Order) {
    let app = App::headless(Default::default()).unwrap();
    // Register first so the cancel is queued before the editor's deferred restore.
    let armed = Rc::new(Cell::new(false));
    let cancel = armed.clone();
    app.on_key_capture(move |cx, key| {
        if key.matches("enter") && cancel.replace(false) {
            let key = if case == Case::ImmediateEscape {
                "escape"
            } else {
                "ctrl+c"
            };
            cx.app().defer(move |cx| {
                cx.app()
                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
            });
        }
    });
    let (ui, relay) = UnixStream::pair().unwrap();
    let home = matches!(case, Case::Home | Case::HomeRetry | Case::HomeClear);
    let gate = ListGate::new(&app, order, home, None);
    let peer_gate = gate.clone();
    let cancel_proxy = app.proxy();
    let received = Rc::new(Cell::new(false));
    let witness = received.clone();
    app.on_message(move |cx, _: &CancelSeen| {
        witness.set(true);
        cx.app().request_redraw();
    });
    let server = std::thread::spawn(move || {
        let mut peer = Peer::new(case);
        peer.cancel_seen = Some(cancel_proxy);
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
    let sending = home || matches!(case, Case::Send | Case::Two | Case::Lost | Case::Queue);
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let screenshot = format!("data:image/png;base64,{SCREENSHOT}");
            let uri = if home {
                screenshot.as_str()
            } else if case == Case::WrongType {
                "data:text/plain;base64,YWJj"
            } else {
                "data:image/png;base64,YWJj"
            };
            let mut files = vec![
                json!({"uri":uri,"name":"/private/test/one.png","mention":{"start":0,"end":9,"text":"[Image 1]"}}),
            ];
            let mut text = CHIP.to_owned();
            if case == Case::Two {
                text = "[Image 1] [PDF 1] describe".into();
                files.push(json!({"uri":"data:application/pdf;base64,YWJj","name":"paper.pdf","mention":{"start":10,"end":17,"text":"[PDF 1]"}}));
            }
            let entry = Draft {
                prompt: json!({"text":text,"files":files,"mode":"normal"}),
                cursor: u32::MAX,
            };
            let mut retry_draft = match case {
                Case::HomeRetry | Case::HomeClear => Some(entry),
                Case::Home => {
                    tui.prompt.drafts.save(None, entry);
                    if order == Order::KeysFirst {
                        tui.navigate(opencode_tui::Route::Home);
                    }
                    None
                }
                _ => {
                    tui.prompt.drafts.save(Some(&SESSION.into()), entry);
                    None
                }
            };
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let draft = tui
                    .textarea
                    .borrow()
                    .as_ref()
                    .map(|a| a.text())
                    .unwrap_or_default();
                let cancelled = matches!(case, Case::Escape | Case::CtrlC | Case::ImmediateEscape | Case::ImmediateCtrlC);
                let title = if cancelled { "Cancelled" } else { "Not sent" };
                if phase == 1 && !home {
                    let expected = if case == Case::Older {
                        "Codex · The agent's own choice"
                    } else if case == Case::Two {
                        "Antigravity · Auto"
                    } else {
                        "Claude · Auto"
                    };
                    if !gate.ready(&tui)
                        || (order == Order::ListsFirst && !screen.contains(expected))
                    {
                        return;
                    }
                }
                let key = match phase {
                    0 if case == Case::Home && screen.contains("Native test") => {
                        assert!(screen.contains("another Mac"));
                        "escape"
                    }
                    0 if screen.contains("Native test") => "enter",
                    1 if screen.contains("Native transcript") && retry_draft.is_some() => {
                        tui.prompt.drafts.save(None, retry_draft.take().unwrap());
                        cx.app().defer(|cx| {
                            for key in ["ctrl+x", "n"] {
                                cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                        return;
                    }
                    1 if home && matches!(&*tui.route(), opencode_tui::Route::Home)
                        && gate.arrived()
                        && (order == Order::KeysFirst || screen.contains("Claude · Auto"))
                        && draft == text && !tui.dialogs.is_open() => "enter",
                    2 if matches!(case, Case::HomeRetry | Case::HomeClear) && screen.contains("one.png")
                        && draft == text && screen.contains("Not sent") => {
                        let cursor = tui.textarea.borrow().as_ref().unwrap().cursor_offset();
                        assert_eq!(cursor as usize, text.len());
                        assert!(matches!(&*tui.route(), opencode_tui::Route::Home));
                        if case == Case::HomeClear { "ctrl+c" } else { "enter" }
                    }
                    3 if case == Case::HomeClear && draft.is_empty()
                        && matches!(&*tui.route(), opencode_tui::Route::Home) => {
                        phase += 1;
                        cx.app().defer(|cx| {
                            for key in ["f", "r", "e", "s", "h", "enter"] {
                                cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                        return;
                    }
                    4 if case == Case::HomeClear && draft.is_empty() && screen.contains("Native transcript")
                        && matches!(&*tui.route(), opencode_tui::Route::Session { id } if id.as_str() == "ses_second") => {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    2 | 3 if home && draft.is_empty() && screen.contains("Native transcript")
                        && matches!(&*tui.route(), opencode_tui::Route::Session { id } if id.as_str() == "ses_child") => {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    1 if matches!(case, Case::ImmediateEscape | Case::ImmediateCtrlC)
                        && screen.contains("Native transcript") && draft == text => {
                        armed.set(true);
                        "enter"
                    }
                    1 if !home && screen.contains("Native transcript") && draft == text => "enter",
                    2 if matches!(case, Case::Escape | Case::CtrlC)
                        && screen.contains("Uploading") =>
                    {
                        assert_eq!(draft, text);
                        if case == Case::Escape {
                            "escape"
                        } else {
                            "ctrl+c"
                        }
                    }
                    2 if !home && sending && draft.is_empty() && screen.contains("Ready") => {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    2 | 3
                        if !sending
                            && draft == text
                            && screen.contains(title)
                            && screen.contains(match case {
                                Case::Older => "is older",
                                Case::Refuse => r#"Claude can't take "one.png"."#,
                                Case::WrongType => "Only images",
                                Case::TooLarge => "takes up to",
                                Case::CutOff => "cut off",
                                _ => "Upload cancelled",
                            }) =>
                    {
                        let cursor = tui.textarea.borrow().as_ref().unwrap().cursor_offset();
                        assert_eq!(cursor as usize, text.len());
                        if matches!(case, Case::Escape | Case::CtrlC) && !received.get(){return;}
                        if cancelled {
                            assert_eq!(tui.toasts.current().unwrap().variant, Default::default());
                        }
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                let first_send = phase == 1;
                let release = gate.clone();
                phase += 1;
                cx.app().defer(move |cx| {
                    if first_send && case == Case::Queue {
                        cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("ctrl+x").unwrap()));
                    }
                    cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    if first_send {
                        release.release();
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                let frame = cx.app().capture().unwrap();
                for row in 0..frame.height {
                    eprintln!("{}", frame.row(row));
                }
                cx.quit()
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(
        !peer.returned_to_previous,
        "Refusal focused the previous session"
    );
    assert_eq!(
        peer.creates,
        usize::from(home) + usize::from(case == Case::HomeClear),
        "{case:?}"
    );
    assert_eq!(peer.submits, usize::from(sending), "{case:?}");
    if matches!(case, Case::ImmediateEscape | Case::ImmediateCtrlC) {
        assert!(peer.begins.is_empty());
    }
    if sending {
        assert_eq!(
            peer.appends,
            if matches!(case, Case::Two | Case::HomeRetry) {
                2
            } else {
                1
            }
        );
    }
    if matches!(case, Case::Escape | Case::CtrlC) {
        assert_eq!(peer.cancels, 1);
    }
    assert!(
        done.get(),
        "{case:?}, {} begins, {} appends",
        peer.begins.len(),
        peer.appends
    );
}

// Keep the original test paths for keys first. Exercise the same cases
// again with the lists already available.
macro_rules! cases {
    ($($name:ident => $case:ident;)*) => {
        $(
            #[test]
            fn $name() {
                run(Case::$case, Order::KeysFirst);
            }
        )*

        mod lists_first {
            use super::*;

            $(
                #[test]
                fn $name() {
                    run(Case::$case, Order::ListsFirst);
                }
            )*
        }
    };
}
cases! {
    home_creates_once_and_sends_a_picture_with_the_first_prompt => Home;
    home_keeps_a_refused_picture_and_retries_in_the_created_session => HomeRetry;
    clearing_refused_home_text_starts_a_second_session_for_the_next_prompt => HomeClear;
    not_loaded_upload => Send;
    png_pdf_and_text => Two;
    cancelling_in_the_submit_callback_keeps_the_picture_and_text => ImmediateEscape;
    escape_keeps_the_draft => Escape;
    ctrl_c_keeps_the_draft => CtrlC;
    agent_refusal_keeps_the_draft => Refuse;
    legacy_keeps_the_draft => Older;
    lost_finalize_recovers => Lost;
    size_refusal_keeps_the_draft => TooLarge;
    type_refusal_keeps_the_draft => WrongType;
    interrupted_stage_keeps_the_draft => CutOff;
    immediate_ctrl_c_keeps_the_picture_and_text => ImmediateCtrlC;
    queue_picture => Queue;
}
#[path = "returned_attachments.rs"]
mod returned_attachments;

#[path = "pdf_refusal.rs"]
mod pdf_refusal;
