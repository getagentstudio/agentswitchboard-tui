//! Native composer, event stream and approval list on the inherited relay.
use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::{App, AppProxy, HeadlessOptions},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

fn recording() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../scripts/verification/tui/live-claude.json"
    ))
    .unwrap()
}

pub(super) struct Follow {
    pub(super) id: u32,
    pub(super) relay: UnixStream,
    pub(super) sequence: u64,
}

impl Follow {
    pub(super) fn send(&mut self, event: Value) {
        self.sequence += 1;
        let record = json!({"phase":"live","cursor":{"epoch":"9","sequence":self.sequence.to_string()},"record":{"sequence":self.sequence,"event":event}});
        let event = format!("event: item\ndata: {record}\n\n");
        self.send_chunk(&event);
    }

    pub(super) fn lose_link(&mut self) {
        self.send_chunk("event: ended\ndata: {\"reason\":\"lost\"}\n\n");
        let mut frame = self.id.to_le_bytes().to_vec();
        frame.extend([2, 5, 0, 0, 0]);
        frame.extend(b"0\r\n\r\n");
        frame.extend(self.id.to_le_bytes());
        frame.extend([3, 0, 0, 0, 0]);
        self.relay.write_all(&frame).unwrap();
    }

    fn send_chunk(&mut self, event: &str) {
        let chunk = format!("{:x}\r\n{event}\r\n", event.len());
        let mut frame = self.id.to_le_bytes().to_vec();
        frame.push(2);
        frame.extend(u32::try_from(chunk.len()).unwrap().to_le_bytes());
        frame.extend(chunk.as_bytes());
        self.relay.write_all(&frame).unwrap();
    }
}

struct Peer {
    page: super::list_order::ListGate,
    proxy: AppProxy,
    subscribed: bool,
    submitted: Arc<AtomicBool>,
    waiting: Arc<AtomicBool>,
    lists: usize,
}
impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn watch_opened(&mut self, id: u32, relay: &UnixStream) {
        self.subscribed = true;
        self.page.allow_reply();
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
        Some(match name {
            "session_list" => {
                json!({"sessions":[{"sessionId":SESSION,"machineId":"desktop","title":"Claude test","workspaceId":WORKSPACE,
                "endpoint":{"endpointId":"claude-local","serviceId":"00000000-0000-7000-8000-000000000001"}}]})
            }
            "session_read_page" => {
                let messages = recording()["turns"]
                    .as_array()?
                    .iter()
                    .map(|r| json!({"items":[r["item"]]}))
                    .collect::<Vec<_>>();
                json!({"kind":"ok","target":args["target"],"page":{"messages":messages,"asOf":{"kind":"savedHistory","historyId":"book","event":"28"},"pinId":"pin","older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}})
            }
            "session_command_submit" => {
                self.submitted.store(true, Ordering::SeqCst);
                if args["request"]["action"]["kind"] == "queuePrompt" {
                    assert_eq!(args["request"]["action"]["parts"][0]["text"], "next");
                    assert!(self.proxy.send(relay_server::PromptSeen(1)).is_ok());
                    return Some(json!({"commandId":args["request"]["requestId"],
                        "outcome":{"kind":"onRecord","receipt":1},
                        "routerReply":{"kind":"answered","ending":{"kind":"queued"}}}));
                }
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":1}})
            }
            "session_approvals_list" => {
                assert!(self.subscribed, "read before follow");
                self.lists += 1;
                if self.waiting.load(Ordering::SeqCst) {
                    json!({"status":"ready","items":[{"kind":"providerApproval","requestId":"r","title":"Awaiting decision","options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]}]})
                } else {
                    json!({"status":"ready","items":[]})
                }
            }
            _ => return None,
        })
    }
}

#[test]
fn queued_prompt_returns_to_ready_after_both_turns_end() {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let page = super::list_order::ListGate::page_after_follow(&app);
    let mut peer = Peer {
        page: page.clone(),
        proxy: app.proxy(),
        subscribed: false,
        submitted: Arc::default(),
        waiting: Arc::default(),
        lists: 0,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut peer),
            Some(page),
        );
    });
    let stream = Rc::new(RefCell::new(None));
    let opened = stream.clone();
    app.on_message(move |cx, follow: &Follow| {
        opened.replace(Some(Follow {
            id: follow.id,
            relay: follow.relay.try_clone().unwrap(),
            sequence: follow.sequence,
        }));
        cx.app().request_redraw();
    });
    let queued = relay_server::prompt_count(&app);
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    run_with_stream(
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
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let screen = frame.text();
                let mut stream = stream.borrow_mut();
                let Some(follow) = stream.as_mut() else { return };
                let keys: &[&str] = match phase {
                    0 if (!screen.contains("esc interrupt") && !screen.contains("Ready")) && screen.contains("+ 1 command") => {
                        follow.send(json!({"kind":"turnActivity","activity":"running","turnId":"first"}));
                        &[]
                    }
                    1 if screen.contains("esc interrupt") =>
                        &["n","e","x","t","ctrl+p","q","u","e","u","e","space","p","r","o","m","p","t"],
                    2 if screen.contains("Queue prompt") => &["enter"],
                    3 if queued.get() == 1 => {
                        follow.send(json!({"kind":"queueSnapshot","paused":null,"entries":[
                            {"entryId":WORKSPACE,"state":"queued","version":1,"order":1,"preview":"next"}]}));
                        &[]
                    }
                    4 if screen.contains("1 waiting") && screen.contains("esc interrupt") => {
                        follow.send(json!({"kind":"turnActivity","activity":"ended","turnId":"first"}));
                        &[]
                    }
                    5 if screen.contains("1 waiting") && !screen.contains("Interrupt turn") && !screen.contains("esc interrupt") => {
                        assert!(!screen.contains("Queued"), "{screen}");
                        follow.send(json!({"kind":"queueSnapshot","paused":null,"entries":[]}));
                        follow.send(json!({"kind":"turnActivity","activity":"running","turnId":"second"}));
                        &[]
                    }
                    6 if screen.contains("esc interrupt") && !screen.contains("1 waiting") => {
                        follow.send(json!({"kind":"turnActivity","activity":"ended","turnId":"second"}));
                        &[]
                    }
                    7 if !screen.contains("Interrupt turn") && ((!screen.contains("esc interrupt") && !screen.contains("Ready")) || screen.contains("Queued")) => {
                        assert!((!screen.contains("esc interrupt") && !screen.contains("Ready")) && !screen.contains("Queued"), "{screen}");
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                phase += 1;
                cx.app().defer(move |cx| for key in keys {
                    cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                });
            });
            install_watchdog(tui);
        },
    ).unwrap();
    server.join().unwrap();
    assert!(done.get());
}

// Drag across the two printed rows and inspect OpenCode's copy payload
// before release, so the test never writes to the host clipboard.
fn check_selected_output(tui: &opencode_tui::Tui, screen: &str) {
    use opentui::input::{Modifiers, MouseButton, MouseEvent, MouseEventKind};
    let (y, row) = screen
        .lines()
        .enumerate()
        .find(|(_, row)| row.trim().trim_start_matches('┃').trim() == "L01")
        .unwrap();
    let x = row.chars().position(|c| c == 'L').unwrap();
    let drag = |kind, x: usize, y: usize| {
        tui.app.dispatch(Event::Mouse(MouseEvent {
            kind,
            x: u16::try_from(x).unwrap(),
            y: u16::try_from(y).unwrap(),
            modifiers: Modifiers::NONE,
        }));
    };
    drag(MouseEventKind::Down(MouseButton::Left), x, y);
    drag(
        MouseEventKind::Drag(MouseButton::Left),
        x + "STEP7-ALLOW-OK".len(),
        y + 1,
    );
    let selected = tui.app.selected_text().expect("shell output selected");
    let copied = opencode_tui::prompt::paste::clipboard_text(tui, &selected);
    assert_eq!(copied, "L01\nSTEP7-ALLOW-OK");
    println!("selection for copy: {copied:?}");
    tui.app.clear_selection();
}

#[test]
fn live_claude_reopens_before_output_shows_requests_and_returns_to_ready() {
    for (width, height) in [(120, 36), (80, 30), (48, 24)] {
        crate::shell_schedule::one_worker!();
        let app = App::headless(HeadlessOptions {
            width,
            height,
            ..Default::default()
        })
        .unwrap();
        crate::shell_schedule::schedule_ui(&app);
        let (ui, relay) = UnixStream::pair().unwrap();
        let waiting = Arc::new(AtomicBool::new(false));
        let submitted = Arc::new(AtomicBool::new(false));
        // Exercise the follow's first read. The store independently fetches
        // forms and permissions as soon as a page is available.
        let page = super::list_order::ListGate::page_after_follow(&app);
        let mut peer = Peer {
            page: page.clone(),
            proxy: app.proxy(),
            subscribed: false,
            submitted: submitted.clone(),
            waiting: waiting.clone(),
            lists: 0,
        };
        let server = std::thread::spawn(move || {
            relay_server::serve_ordered(
                relay,
                Arc::default(),
                false,
                None,
                Some(&mut peer),
                Some(page),
            );
            peer.lists
        });
        let stream = Rc::new(RefCell::new(None));
        let opened = stream.clone();
        app.on_message(move |cx, follow: &Follow| {
            opened.replace(Some(Follow {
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
                session: None,
                workspace: Some(WORKSPACE.parse().unwrap()),
            },
            Arc::new(ManualLinkClock::new()),
            None,
            |tui| {
                let mut phase = 0;
                opencode_tui::dialogs::settings::update(tui, |value| {
                    value["session"]["verbosity"] = "medium".into()
                });
                let data = recording();
                let window = tui.weak();
                tui.app.on_headless_frame(move |cx,frame|{
                    let raw=(0..frame.height).map(|y|frame.row(y)).collect::<Vec<_>>().join("\n");
                    assert!(!raw.contains("```") && !raw.contains("currentValue") && !raw.contains("[{\""),"{raw}");
                    let output=raw.lines().map(|line|line.trim().trim_start_matches('┃').trim()).collect::<Vec<_>>().windows(2).any(|pair|pair==["L01","STEP7-ALLOW-OK"]);
                    let keys:&[&str]=match phase {
                        0 if raw.contains("Claude test")=>&["enter"],
                        1 if raw.contains("Stopped") && stream.borrow().is_some()=>&["g","o","enter"],
                        2 if submitted.load(Ordering::SeqCst) && (!raw.contains("esc interrupt") && !raw.contains("Ready"))=>{
                            let mut guard=stream.borrow_mut();
                            let follow=guard.as_mut().unwrap();
                            follow.send(json!({"kind":"turnActivity","activity":"running","turnId":"turn-0"}));
                            follow.send(json!({"kind":"sessionItem","item":data["liveScript"][0][0]}));
                            waiting.store(true,Ordering::SeqCst);
                            follow.send(json!({"kind":"approvalsChanged"}));
                            &[]
                        }
                        3 if raw.contains("esc interrupt") && raw.contains("asks:") && raw.contains("ALLOWED-707")=>{
                            assert!(raw.contains("…") && !output,"{raw}");
                            println!("{width} before output: {raw}");
                            let mut guard=stream.borrow_mut();
                            let follow=guard.as_mut().unwrap();
                            waiting.store(false,Ordering::SeqCst);
                            follow.send(json!({"kind":"approvalsChanged"}));
                            follow.send(json!({"kind":"turnActivity","activity":"ended","turnId":"turn-0"}));
                            &[]
                        }
                        4 if raw.contains("Stopped") && (!raw.contains("esc interrupt") && !raw.contains("Ready"))=>{
                            assert!(!output && !raw.contains("esc interrupt"),"{raw}");
                            stream.borrow_mut().as_mut().unwrap().send(json!({"kind":"sessionItem","item":data["liveScript"][0][1]}));
                            &[]
                        }
                        5 if !raw.contains("Stopped") && (!raw.contains("esc interrupt") && !raw.contains("Ready")) && output && !raw.contains("asks:")=>{
                            assert!(!raw.contains("esc interrupt") && !raw.contains("Unsupported"),"{raw}");
                            println!("{width} after end: {raw}");
                            let tui = window.upgrade().unwrap();
                            let finished = seen.clone();
                            phase += 1;
                            cx.app().defer(move |cx| {
                                check_selected_output(&tui, &raw);
                                finished.set(true);
                                cx.quit();
                            });
                            return;
                        }
                        _=>return,
                    };
                    println!("width {width} phase {phase}");
                    phase+=1;
                    cx.app().defer(move |cx| for key in keys {
                        cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    });
                });
                install_watchdog(tui);
            },
        );
        assert_eq!(result, Ok(()));
        assert!(server.join().unwrap() >= 3);
        assert!(done.get(), "{width}");
    }
}

fn install_watchdog(tui: &opencode_tui::Tui) {
    let _watchdog = tui.app.set_timeout(Duration::from_secs(8), |cx| {
        let frame = cx.app().capture().unwrap();
        for y in 0..frame.height {
            eprintln!("{}", frame.row(y));
        }
        cx.quit();
    });
}
