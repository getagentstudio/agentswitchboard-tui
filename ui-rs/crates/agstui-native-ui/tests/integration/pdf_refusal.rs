//! A refused attachment must not move the rest of the draft or send a path to a different Mac.
use super::*;

const MESSAGE: &str = "Claude can't take PDFs as attachments. Write the file's path in the prompt, and Claude reads it.";
const PATH: &str = "/tmp/reader notes.pdf";
const BEFORE: &str = "describe [PDF 1] beside [Image 1]";

struct PdfPeer {
    pasting: Option<RefusedPaste>,
    local: bool,
    files: Peer,
}

impl relay_server::Script for PdfPeer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        if name == "session_list" {
            let endpoint = json!({"endpointId":"codex-local","serviceId":"00000000-0000-0000-0000-000000000001"});
            let session = if self.files.creates == 0 {
                SESSION
            } else {
                "ses_child"
            };
            return Some(
                json!({"sessions":[{"sessionId":session,"machineId":"chosen","workspaceId":WORKSPACE,"title":"Native test","endpoint":endpoint}],
                "machines":[{"machineId":"chosen","thisMac":self.local,"reachable":true,"endpoints":[endpoint]},
                {"machineId":"other","thisMac":!self.local,"reachable":true,"endpoints":[]}],
                "workspaces":[{"workspaceId":WORKSPACE,"machineId":"chosen"}]}),
            );
        }
        if name == "session_capabilities"
            && matches!(
                self.pasting,
                Some(RefusedPaste::LargePath | RefusedPaste::LargeUnsupported)
            )
        {
            let mut caps = self.files.reply(name, args)?;
            if matches!(self.pasting, Some(RefusedPaste::LargePath)) {
                caps["attachments"]["mediaTypes"] = json!(["application/pdf"]);
            }
            caps["attachments"]["maxBytes"] = 2.into();
            return Some(caps);
        }
        if name == "session_command_submit"
            && let Some(file) = self.pasting
        {
            assert_eq!(
                args["request"]["action"]["parts"],
                json!([{"kind":"text","text":paste_text(self.local,file)}])
            );
            return self.files.reply(name, args);
        }
        if name == "session_command_submit" {
            assert!(self.local);
            let Some(text) = args["request"]["action"]["parts"][0]["text"].as_str() else {
                panic!("missing prompt text");
            };
            if self.files.creates > 0 {
                assert_eq!(text, format!("describe {PATH}"));
            } else if self.files.begins.is_empty() {
                assert_eq!(text.trim_end(), format!("describe {PAPER}"));
            } else {
                assert_eq!(text, BEFORE.replace("[PDF 1]", PATH));
            }
            assert!(!text.contains("[PDF 1]"));
        }
        self.files.reply(name, args)
    }
}

fn exercise(local: bool, path_known: bool) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let sent = relay_server::prompt_count(&app);
    let proxy = app.proxy();
    let server = std::thread::spawn(move || {
        let mut peer = PdfPeer {
            pasting: None,
            local,
            files: Peer::new(Case::Send),
        };
        peer.files.events = Some(proxy);
        relay_server::serve_ordered(relay, Arc::default(), false, None, Some(&mut peer), None);
        peer.files
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            session: None,
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let files = json!([
                {"uri":"data:application/pdf;base64,YWJj","name":"reader notes.pdf",
                 "path":path_known.then_some(PATH),"mention":{"start":9,"end":16,"text":"[PDF 1]"}},
                {"uri":"data:image/png;base64,YWJj","name":"one.png",
                 "mention":{"start":24,"end":33,"text":"[Image 1]"}}
            ]);
            tui.prompt.drafts.save(
                Some(&SESSION.into()),
                Draft {
                    prompt: json!({"text":BEFORE,"mode":"normal","files":files}),
                    cursor: u32::MAX,
                },
            );
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = ui
                    .textarea
                    .borrow()
                    .as_ref()
                    .map(|area| area.text())
                    .unwrap_or_default();
                let screen = frame.text();
                match phase {
                    0 if screen.contains("Native test") => {}
                    1 if text == BEFORE && screen.contains("Claude · Auto") => {}
                    2 if ui
                        .toasts
                        .current()
                        .is_some_and(|toast| toast.title.as_deref() == Some("Not sent")) =>
                    {
                        assert_eq!(ui.toasts.current().unwrap().message, MESSAGE);
                        if !local || !path_known {
                            assert_eq!(text, BEFORE);
                            observed.set(true);
                            cx.quit();
                            return;
                        }
                        if text == BEFORE {
                            return;
                        }
                        assert_eq!(text, BEFORE.replace("[PDF 1]", PATH));
                    }
                    3 if sent.get() == 1
                        && text.is_empty()
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready")) =>
                    {
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                }
                phase += 1;
                cx.app().defer(|cx| {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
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
    assert!(done.get());
    assert_eq!(peer.submits, usize::from(local && path_known));
    assert_eq!(peer.begins.len(), peer.submits);
}
#[test]
fn local_pdf_retry_sends_the_path_and_preserves_the_image() {
    exercise(true, true);
}
#[test]
fn remote_pdf_refusal_does_not_expose_the_path() {
    exercise(false, true);
}
#[test]
fn a_missing_pdf_path_is_not_invented() {
    exercise(true, false);
}

const PAPER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/reader notes.pdf"
);

#[derive(Clone, Copy, Debug)]
enum RefusedPaste {
    PdfPath,
    PdfData,
    LargePath,
    LargeUnsupported,
    LargeData,
}

fn paste_text(local: bool, file: RefusedPaste) -> String {
    if local && matches!(file, RefusedPaste::PdfPath) {
        format!("describe {PAPER} now")
    } else {
        "describe now".into()
    }
}

fn paste_refused(local: bool, home: bool, width: u16, file: RefusedPaste) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width,
        height: if width == 48 { 24 } else { 30 },
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let sent = relay_server::prompt_count(&app);
    let proxy = app.proxy();
    let server = std::thread::spawn(move || {
        let mut peer = PdfPeer {
            local,
            pasting: Some(file),
            files: Peer::new(if home { Case::Home } else { Case::Send }),
        };
        peer.files.events = Some(proxy);
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer.files
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            session: Some(SESSION.parse().unwrap()),
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = usize::from(!home);
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = ui
                    .textarea
                    .borrow()
                    .as_ref()
                    .map(|a| a.text())
                    .unwrap_or_default();
                let screen = frame.text();
                match phase {
                    0 if screen.contains("Native transcript")
                        && screen.contains("Claude · Auto") =>
                    {
                        cx.app().defer(|cx| {
                            for key in ["ctrl+x", "n"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    1 if screen.contains("Claude · Auto")
                        && !ui.dialogs.is_open()
                        && (!home || matches!(&*ui.route(), opencode_tui::Route::Home)) =>
                    {
                        assert_eq!(matches!(&*ui.route(), opencode_tui::Route::Home), home);
                        cx.app().defer(move |cx| {
                            for c in "describe".chars() {
                                cx.app().dispatch(Event::Key(
                                    KeyEvent::from_shortcut(&c.to_string()).unwrap(),
                                ));
                            }
                            for key in ["space", "n", "o", "w", "left", "left", "left"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                            let paste = match file {
                                RefusedPaste::PdfPath
                                | RefusedPaste::LargePath
                                | RefusedPaste::LargeUnsupported => PAPER.to_owned(),
                                RefusedPaste::PdfData => {
                                    "data:application/pdf;base64,JVBERi0=".into()
                                }
                                RefusedPaste::LargeData => {
                                    format!("data:image/png;base64,{}", "YWJj".repeat(3_495_254))
                                }
                            };
                            cx.app().dispatch(Event::Paste(paste));
                        });
                    }
                    2 if ui.toasts.current().is_some() => {
                        let notice = ui.toasts.current().unwrap().message;
                        match file {
                            RefusedPaste::PdfPath
                            | RefusedPaste::PdfData
                            | RefusedPaste::LargeUnsupported => {
                                assert_eq!(notice, MESSAGE);
                                if !screen.contains("reads it.") {
                                    return;
                                }
                            }
                            RefusedPaste::LargeData | RefusedPaste::LargePath => {
                                assert!(notice.contains("takes up to"), "{notice}")
                            }
                        }
                        assert_eq!(
                            text,
                            paste_text(local, file),
                            "{file:?} local={local} home={home}"
                        );
                        assert!(
                            !screen.contains("[PDF")
                                && !screen.contains("[Image")
                                && (matches!(file, RefusedPaste::PdfPath) && local
                                    || !screen.contains(PAPER))
                        );
                        println!("paste {file:?} local={local} home={home} {width} {notice}");
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                        });
                    }
                    3 if sent.get() == 1
                        && text.is_empty()
                        && screen.contains("Native transcript")
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready")) =>
                    {
                        observed.set(true);
                        cx.quit();
                    }
                    _ => return,
                }
                phase += 1;
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                eprintln!("{}", cx.app().capture().unwrap().text());
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(done.get(), "{file:?} local={local} home={home}");
    assert_eq!(peer.submits, 1);
    assert_eq!(peer.creates, usize::from(home));
    assert!(peer.begins.is_empty());
}
#[test]
fn remote_pdf_path_paste_leaves_only_the_draft_at_48() {
    paste_refused(false, false, 48, RefusedPaste::PdfPath);
}
#[test]
fn only_a_local_pdf_path_inserts_at_the_cursor_on_home_and_in_session() {
    for local in [false, true] {
        for home in [false, true] {
            paste_refused(local, home, 80, RefusedPaste::PdfPath);
        }
    }
}
#[test]
fn local_and_remote_pdf_data_leave_only_the_draft() {
    for local in [false, true] {
        for home in [false, true] {
            paste_refused(local, home, 80, RefusedPaste::PdfData);
        }
    }
}
#[test]
fn the_session_size_limit_applies_to_paths_on_either_mac() {
    for local in [false, true] {
        paste_refused(local, false, 80, RefusedPaste::LargePath);
        paste_refused(local, false, 80, RefusedPaste::LargeUnsupported);
    }
}
#[test]
fn local_and_remote_large_data_leave_only_the_draft() {
    for local in [false, true] {
        for home in [false, true] {
            paste_refused(local, home, 80, RefusedPaste::LargeData);
        }
    }
}

#[test]
fn home_reuses_the_local_session_after_refusing_a_pdf() {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let sent = relay_server::prompt_count(&app);
    let proxy = app.proxy();
    let server = std::thread::spawn(move || {
        let mut peer = PdfPeer {
            pasting: None,
            local: true,
            files: Peer::new(Case::Home),
        };
        peer.files.events = Some(proxy);
        relay_server::serve_ordered(relay, Arc::default(), false, None, Some(&mut peer), None);
        peer.files
    });
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            session: None,
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            let file = json!({"uri":"data:application/pdf;base64,YWJj","name":"reader notes.pdf","path":PATH,"mention":{"start":9,"end":16,"text":"[PDF 1]"}});
            tui.prompt.drafts.save(
                None,
                Draft {
                    prompt: json!({"text":"describe [PDF 1]","mode":"normal","files":[file]}),
                    cursor: u32::MAX,
                },
            );
            tui.navigate(opencode_tui::Route::Home);
            let window = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                let key = match phase {
                    0 if screen.contains("Native test") => "escape",
                    1 if screen.contains("describe [PDF 1]")
                        && screen.contains("Claude · Auto") =>
                    {
                        "enter"
                    }
                    2 if screen.contains("Not sent") && screen.contains(PATH) => {
                        assert_eq!(ui.toasts.current().unwrap().message, MESSAGE);
                        "enter"
                    }
                    3 if sent.get() == 1 && screen.contains("Native transcript") => {
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                phase += 1;
                cx.app().defer(move |cx| {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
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
    assert_eq!(peer.creates, 1);
    assert_eq!(peer.submits, 1);
    assert!(peer.begins.is_empty());
}
