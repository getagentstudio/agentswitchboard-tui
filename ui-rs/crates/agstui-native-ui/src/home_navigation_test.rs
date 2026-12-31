//! Queue real Home and session actions while the peer holds a specific reply.
use super::*;
use opencode_tui::Tui;
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    LateSuccess,
    Typing,
    Carry,
    Cycle,
    Reverse,
    LostRelay,
    MissingMac,
    MissingSession,
    Refused,
}
fn exercise_navigation(case: Case) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let (started, seen) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    let cycle = matches!(case, Case::Carry | Case::Cycle | Case::Reverse);
    let attached = matches!(case, Case::MissingSession | Case::Refused);
    let session = attached || case == Case::LostRelay;
    let mut script = TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order: if cycle {
                Order::CycleAgent
            } else {
                Order::LateSuccess
            },
            creates: vec![],
            prompts: vec![],
            uploads: 0,
        }),
        ..Default::default()
    };
    if cycle {
        script.hold_options = Some((started, wait));
    } else if matches!(case, Case::LateSuccess | Case::Typing) {
        script.hold_create = Some((started, wait));
    }
    let calls = Arc::new(Mutex::new(script));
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
        .unwrap(),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    let first = if cycle { SECOND } else { FIRST };
    assert!(runtime.block_on(transport.refresh_sessions()));
    assert!(runtime.block_on(transport.open_session(first)));
    let (release, released) = watch::channel(
        if cycle || matches!(case, Case::LateSuccess | Case::Typing) {
            BOTH
        } else {
            0
        },
    );
    let adapter = Arc::new(DelayedLists {
        home: !session,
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
    let report = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let done = Rc::new(Cell::new(false));
    let complete = done.clone();
    let source = transport.clone();
    let recorded = calls.clone();
    let resume_lists = release.clone();
    let mounted = move |tui: &Rc<Tui>| {
        let blocked = Rc::new(Cell::new(false));
        let ready = blocked.clone();
        if cycle || matches!(case, Case::LateSuccess | Case::Typing) {
            tui.app.spawn(seen, move |cx, result| {
                result.unwrap();
                ready.set(true);
                cx.app().request_redraw();
            });
        }
        let weak = tui.weak();
        let mut phase = 0;
        let mut answer = Some(resume);
        let mut picked = None;
        // A render can see the transport close before PromptWait receives its
        // Refresh. Check the failure reason on the first frame after that message.
        let relay_refreshed = Rc::new(Cell::new(false));
        let acknowledged = relay_refreshed.clone();
        let relay = source.clone();
        tui.app
            .on_message(move |_, _: &crate::desktop_actions::Refresh| {
                if relay.relay_is_closed() {
                    acknowledged.set(true);
                }
            });
        let settled = Rc::new(Cell::new(false));
        tui.app.on_headless_frame(move |cx, frame| {
            let ui = weak.upgrade().unwrap();
            let screen = frame.text();
            let home = matches!(&*ui.route(), Route::Home);
            let keys: &[&str] = match phase {
                0 if cycle
                    && screen.contains("Transcript ses_two")
                    && screen.contains("Claude · Plan") =>
                {
                    &["ctrl+x", "n"]
                }
                0 if !cycle && !session && screen.contains("Transcript ses_one") => {
                    &["ctrl+x", "n"]
                }
                1 if cycle && home && blocked.get() => {
                    assert!(ui.local.agents().len() >= 3);
                    assert_eq!(source.home_offers_agent("Claude · Plan"), None);
                    let resume = answer.take().unwrap();
                    if case == Case::Carry {
                        resume.send(()).unwrap();
                        phase += 1;
                        return;
                    }
                    let before = ui.local.agent().unwrap().id;
                    if case == Case::Cycle {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("shift+tab").unwrap()));
                    } else {
                        ui.keymap.dispatch("agent.cycle.reverse", None);
                    }
                    let chosen = ui.local.agent().unwrap().id;
                    assert_ne!(chosen, before);
                    assert_ne!(chosen.as_str(), "Claude · Plan");
                    picked = Some(chosen);
                    resume.send(()).unwrap();
                    phase += 1;
                    return;
                }
                2 if cycle
                    && ui
                        .local
                        .models(|rows| rows.iter().any(|m| m.id == "default"))
                    && source.home_offers_agent("Claude · Plan") == Some(true) =>
                {
                    if case == Case::Carry {
                        assert_eq!(ui.local.agent().unwrap().id.as_str(), "Claude · Auto");
                    } else {
                        assert_eq!(ui.local.agent().unwrap().id, *picked.as_ref().unwrap());
                    }
                    &[]
                }
                1 if matches!(case, Case::LateSuccess | Case::Typing)
                    && home
                    && screen.contains("Claude · Auto") =>
                {
                    &["g", "o", "enter"]
                }
                2 if matches!(case, Case::LateSuccess | Case::Typing) && blocked.get() && !home => {
                    let answer = answer.take().unwrap();
                    if case == Case::Typing {
                        phase = 4;
                        cx.app().defer(move |cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("z").unwrap()));
                            answer.send(()).unwrap();
                        });
                        return;
                    }
                    let client = source.clone();
                    let finished = settled.clone();
                    cx.app().defer(move |_| {
                        ui.navigate(Route::Home);
                        assert!(client.session_machine(SECOND).is_none());
                        ui.app.spawn(
                            async move {
                                answer.send(()).unwrap();
                                client.wait_for_home().await
                            },
                            move |cx, current| {
                                assert!(current, "late success focused a background session");
                                finished.set(true);
                                cx.app().request_redraw();
                            },
                        );
                    });
                    phase += 1;
                    return;
                }
                4 if case == Case::Typing
                    && matches!(&*ui.route(),Route::Session{id} if id.as_str()==SECOND)
                    && screen.contains("Transcript ses_two") =>
                {
                    assert_eq!(
                        editor_state(&ui).unwrap().0,
                        "z",
                        "the second message must follow the real session"
                    );
                    &[]
                }
                3 if matches!(case, Case::LateSuccess | Case::Typing) && settled.get() => {
                    assert!(home);
                    assert!(source.home_is_current());
                    assert_eq!(source.session_machine(SECOND).as_deref(), Some(WORKSPACE));
                    assert_eq!(recorded.lock().unwrap().focus, [FIRST]);
                    if !ui.data.read(|state| state.session(SECOND).is_some())
                        || !screen.contains("Not sent")
                        || !editor_state(&ui).is_some_and(|(text, _)| text == "go")
                    {
                        return;
                    }
                    assert!(!source.has_home_retry());
                    &[]
                }
                0 if session && screen.contains("Transcript ses_one") && arrived.get() == BOTH => {
                    phase = 1;
                    &["g", "o", "enter"]
                }
                1 if case == Case::MissingMac && home && arrived.get() == BOTH => {
                    &["g", "o", "enter"]
                }
                2 if (session || case == Case::MissingMac) && screen.contains("Waiting for ") => {
                    let client = source.clone();
                    let refreshed = settled.clone();
                    let peer = recorded.clone();
                    ui.app.spawn(
                        async move {
                            if case == Case::LostRelay {
                                client.relay_closed();
                                return;
                            }
                            if case == Case::Refused {
                                peer.lock().unwrap().home.as_mut().unwrap().order =
                                    Order::RefuseCatalog;
                                client.load_focused_choices(FIRST).await;
                            }
                            peer.lock().unwrap().home.as_mut().unwrap().order = Order::Gone;
                            assert!(client.refresh_sessions().await);
                        },
                        move |cx, ()| {
                            refreshed.set(true);
                            cx.app().request_redraw();
                        },
                    );
                    phase += 1;
                    return;
                }
                3 if attached && settled.get() => {
                    assert!(!home);
                    assert!(screen.contains("Waiting for "), "{screen}");
                    assert_eq!(editor_state(&ui).unwrap().0, "go");
                    assert!(
                        recorded
                            .lock()
                            .unwrap()
                            .home
                            .as_ref()
                            .unwrap()
                            .prompts
                            .is_empty()
                    );
                    if case == Case::Refused {
                        assert_eq!(
                            source.catalog_notice().as_deref(),
                            Some("This session's choices aren't available to you.")
                        );
                    }
                    resume_lists.send_replace(BOTH);
                    phase = 5;
                    return;
                }
                5 if attached
                    && !recorded
                        .lock()
                        .unwrap()
                        .home
                        .as_ref()
                        .unwrap()
                        .prompts
                        .is_empty() =>
                {
                    assert!(!home);
                    &[]
                }
                3 if (session || case == Case::MissingMac)
                    && (case != Case::LostRelay || relay_refreshed.get())
                    && !screen.contains("Waiting for ") =>
                {
                    assert_eq!(editor_state(&ui).unwrap().0, "go");
                    let reason = ui
                        .toasts
                        .current()
                        .expect("the failed hold needs a reason")
                        .message;
                    assert_eq!(reason, "Not connected. Your text is still here.");
                    &[]
                }
                _ => return,
            };
            if keys.is_empty() {
                complete.set(true);
                cx.quit();
                return;
            }
            phase += 1;
            cx.app().defer(move |cx| {
                for key in keys {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                }
            });
        });
        tui.app.set_timeout(super::super::WATCHDOG, |cx| cx.quit());
    };
    run_with_adapter(
        &app,
        transport,
        clock,
        Route::Session { id: first.into() },
        report,
        adapter,
        mounted,
    )
    .unwrap();
    drop(release);
    guard.stop(&runtime).unwrap();
    server.abort();
    let observed = calls.lock().unwrap();
    assert!(done.get(), "{case:?}, focus {:?}", observed.focus);
    assert_eq!(
        observed.home.as_ref().unwrap().prompts.len(),
        usize::from(case == Case::Typing || attached)
    );
    if attached {
        let prompt = &observed.home.as_ref().unwrap().prompts[0];
        assert_eq!(prompt["target"]["sessionId"], FIRST);
        assert_eq!(prompt["request"]["action"]["parts"][0]["text"], "go");
    }
}

#[test]
fn typing_before_creation_settles_keeps_the_draft_on_the_real_tab() {
    exercise_navigation(Case::Typing);
}

#[test]
fn returning_before_success_keeps_home_in_front() {
    exercise_navigation(Case::LateSuccess);
}
#[test]
fn forward_cycle_during_home_load_wins() {
    exercise_navigation(Case::Cycle);
}
#[test]
fn reverse_cycle_during_home_load_wins() {
    exercise_navigation(Case::Reverse);
}
#[test]
fn relay_loss_during_session_hold() {
    exercise_navigation(Case::LostRelay);
}
#[test]
fn mac_disappears_during_home_hold() {
    exercise_navigation(Case::MissingMac);
}
#[test]
fn empty_directory_keeps_the_held_prompt_attached() {
    exercise_navigation(Case::MissingSession);
}
#[test]
fn choices_refusal_does_not_revoke_the_attached_session() {
    exercise_navigation(Case::Refused);
}

#[test]
fn no_cycle_keeps_the_carried_agent_when_options_arrive() {
    exercise_navigation(Case::Carry);
}

#[path = "home_start_mode_test.rs"]
mod home_start_mode;

#[test]
fn home_refuses_reserved_words_before_creation() {
    use super::super::dialog_input::{shell_at, type_text};
    use super::home_enter::peer;
    for word in ["btw", "side", "usage"] {
        shell_at(
            peer(Order::Explicit),
            Route::Home,
            move |ui, source, calls, _| {
                let window = ui.weak();
                let mut typed = false;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = window.upgrade().unwrap();
                    let text = format!("/{word} hello");
                    if !typed && ui.dialogs.is_open() {
                        cx.app().defer(move |_| ui.dialogs.clear());
                    } else if !typed && ui.local.catalog_ready() && source.start_folder().is_some()
                    {
                        typed = true;
                        cx.app().defer(move |cx| {
                            type_text(cx.app(), &text);
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    } else if typed
                        && frame.text().contains(&if matches!(word, "usage" | "btw") {
                            format!("Open a chat first, then use /{word}.")
                        } else {
                            format!("No command or skill called /{word}.")
                        })
                    {
                        assert_eq!(ui.textarea.borrow().as_ref().unwrap().text(), text);
                        let calls = calls.lock().unwrap();
                        let peer = calls.home.as_ref().unwrap();
                        assert!(peer.prompts.is_empty() && peer.creates.is_empty());
                        cx.quit();
                    }
                });
            },
        );
    }
}
