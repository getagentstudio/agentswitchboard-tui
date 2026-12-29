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
    Remove,
    RemoveSlash,
    HomeRemoveSlash,
    HomeRetry,
    Large,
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
const LARGE_BYTES: usize = 256 * 1024;
static LARGE_IMAGE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut raw = STANDARD.decode(SCREENSHOT).unwrap();
    raw.resize(LARGE_BYTES, 0);
    STANDARD.encode(raw)
});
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
    events: Option<opentui::app::AppProxy>,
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
            events: None,
        }
    }
}
#[path = "attachment_peer.rs"]
mod attachment_peer;

struct CancelSeen;
fn run(case: Case, order: Order) {
    exercise(case, order, None);
}

#[test]
fn remove_picture_chip_preserves_text() {
    run(Case::Remove, Order::ListsFirst);
    run(Case::RemoveSlash, Order::ListsFirst);
    run(Case::HomeRemoveSlash, Order::KeysFirst);
}
#[test]
fn retry_receipt_after_the_provisional_tab_paints() {
    exercise(
        Case::HomeRetry,
        Order::KeysFirst,
        Some("session_command_submit"),
    );
}

#[test]
fn retry_after_the_first_tab_paints_before_refusal() {
    exercise(
        Case::HomeRetry,
        Order::KeysFirst,
        Some("session_attachment_finalize"),
    );
}

fn exercise(case: Case, order: Order, held_tool: Option<&'static str>) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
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
    let home = matches!(
        case,
        Case::Home | Case::HomeRetry | Case::HomeClear | Case::HomeRemoveSlash
    );
    let gate = ListGate::new(&app, order, home, None);
    let peer_gate = gate.clone();
    let cancel_proxy = app.proxy();
    let sent = relay_server::prompt_count(&app);
    let received = Rc::new(Cell::new(false));
    let witness = received.clone();
    app.on_message(move |cx, _: &CancelSeen| {
        witness.set(true);
        cx.app().request_redraw();
    });
    let server = std::thread::spawn(move || {
        let mut peer = Peer::new(case);
        peer.events = Some(cancel_proxy);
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
    let sending = (home && case != Case::HomeRemoveSlash)
        || matches!(
            case,
            Case::Large | Case::Send | Case::Two | Case::Lost | Case::Queue
        );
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
            let image = if case == Case::Large {
                LARGE_IMAGE.as_str()
            } else {
                SCREENSHOT
            };
            let screenshot = format!("data:image/png;base64,{image}");
            let uri = if home || case == Case::Large {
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
                Case::Home | Case::HomeRemoveSlash => {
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
                if case==Case::HomeRetry {eprintln!("retry phase={phase} home={} child={} draft_empty={} transcript={} ready_note={}", matches!(&*tui.route(),opencode_tui::Route::Home),matches!(&*tui.route(),opencode_tui::Route::Session{id} if id.as_str()=="ses_child"), draft.is_empty(),screen.contains("Native transcript"),screen.contains("Chat ready")); }
                if phase == 1 && !home {
                    let expected = if case == Case::Older {
                        "Codex · Default"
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
                if matches!(case, Case::Remove | Case::RemoveSlash | Case::HomeRemoveSlash) && phase >= 1 {
                    if phase == 1 && draft == CHIP && !screen.contains("Remove files") {
                        phase = 2;
                        cx.app().defer(move |cx| {
                            if case != Case::Remove {
                                let area = tui.textarea.borrow().as_ref().unwrap().clone();
                                area.set_cursor_offset(0);
                                area.insert("/remove-attachments ");
                                cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                            } else {
                                tui.keymap.dispatch("switchboard.remove_files",None);
                            }
                        });
                    } else if phase == 2 && draft == " describe" && !screen.contains("Remove files") {
                        seen.set(true);
                        cx.quit();
                    }
                    return;
                }
                let late_refusal=held_tool==Some("session_attachment_finalize");
                if ((late_refusal && phase==2) || (held_tool==Some("session_command_submit") && phase==3)) && gate.arrived() &&
                    matches!(&*tui.route(),opencode_tui::Route::Session{id} if id.as_str()!="ses_child") {
                    gate.release();
                }
                let key = match phase {
                    0 if matches!(case, Case::Home | Case::HomeRemoveSlash) && screen.contains("Native test") => {
                        assert!(!screen.contains("another Mac"));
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
                        if held_tool==Some("session_command_submit") {gate.hold_next("session_command_submit");}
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
                    2 if !home && sending && sent.get()==1 && draft.is_empty() && (!screen.contains("esc interrupt") && !screen.contains("Ready")) => {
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
                        if late_refusal {release.hold_next("session_attachment_finalize");}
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
        usize::from(home && case != Case::HomeRemoveSlash) + usize::from(case == Case::HomeClear),
        "{case:?}"
    );
    assert_eq!(peer.submits, usize::from(sending), "{case:?}");
    if matches!(case, Case::ImmediateEscape | Case::ImmediateCtrlC) {
        assert!(peer.begins.is_empty());
    }
    if sending {
        assert_eq!(
            peer.appends,
            if matches!(case, Case::Two | Case::HomeRetry | Case::Large) {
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

// Isolate the upload path for the runner's duration report, with no rendering
// and no timing threshold. The peer checks the digest and the actual bytes.
#[test]
fn quarter_mib_encode_hash_and_send_over_fd3() {
    use adapter_api::transport::{Request, Transport};
    use agstui_opencode_transport::{
        Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient, SwitchboardTransport,
    };
    crate::shell_schedule::one_worker!();
    let runtime = tokio::runtime::Handle::current();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = Peer::new(Case::Large);
        relay_server::serve_ordered(relay, Arc::default(), false, None, Some(&mut peer), None);
        peer
    });
    ui.set_nonblocking(true).unwrap();
    let (mux, driver) = Fd3MuxClient::new(tokio::net::UnixStream::from_std(ui).unwrap());
    let driver = runtime.spawn(driver);
    runtime.block_on(async {
        let backend=Fd3GatewayBackend::new(Arc::new(Fd3HttpClient::new(mux)));
        let transport=SwitchboardTransport::new(Arc::new(backend), Arc::new(ManualLinkClock::new()),
            Arc::new(||uuid::Uuid::now_v7().to_string()),Default::default()).unwrap()
            .with_workspace_filter(Some(WORKSPACE.into()))
            .with_attachment_digest(opencode_util::hash::sha256_hex);
        assert!(transport.refresh_sessions().await);
        assert!(transport.open_session(SESSION).await);
        transport.load_focused_choices(SESSION).await;
        let file=json!({"uri":format!("data:image/png;base64,{}",LARGE_IMAGE.as_str()),"name":"one.png"});
        let request=Request{url:format!("http://switchboard.invalid/api/session/{SESSION}/prompt").parse().unwrap(),
            method:"POST",headers:vec![],body:Some(json!({"text":"describe","files":[file]}).to_string().into())};
        assert_eq!(transport.send(request).await.unwrap().status,200);
    });
    driver.abort();
    let peer = server.join().unwrap();
    assert_eq!(
        (
            peer.begins.len(),
            peer.appends,
            peer.stored.len(),
            peer.submits
        ),
        (1, 2, 1, 1)
    );
}
#[test]
fn quarter_mib_image_crosses_the_composer_and_relay() {
    run(Case::Large, Order::ListsFirst);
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
