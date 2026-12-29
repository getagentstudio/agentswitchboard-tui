use super::{App, Arc, Cell, FIRST, Rc, Route, SECOND, TabCalls, WATCHDOG, json, serve_tabs};
use crate::shell_assembly::{ShutdownGuard, SwitchboardTransport, run_shell};
use agentstudio_gateway_contract::session_read_wire::{DecimalPosition, SearchHitRef};
use agentstudio_test_support::ManualLinkClock;
use agstui_opencode_transport::{Fd3GatewayBackend, Fd3HttpClient, Fd3MuxClient};
use agstui_switchboard_plugin::PluginAction;
use opentui::input::{Event, KeyCode, KeyEvent, Modifiers};

pub(super) fn session_list(calls: &TabCalls) -> serde_json::Value {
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
    if calls.archived_first {
        list["sessions"][0]["sessionState"] = json!("ended");
    }
    list
}

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    List,
    Search,
    Launch,
    Tab,
}

#[test]
fn archive_then_show_archived_and_keep_refused_prompt() {
    exercise(Entry::List);
}
#[test]
fn read_archived_search_hit() {
    exercise(Entry::Search);
}
#[test]
fn start_with_archived_session() {
    exercise(Entry::Launch);
}
#[test]
fn return_to_archived_tab() {
    exercise(Entry::Tab);
}

fn submit(app: &App, text: &str) {
    for ch in text.chars() {
        app.dispatch(Event::Key(KeyEvent::new(
            KeyCode::Char(ch),
            Modifiers::NONE,
        )));
    }
    app.dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
}

fn exercise(entry: Entry) {
    exercise_history(entry, false);
}

#[test]
fn refused_archive_from_list() {
    exercise_history(Entry::List, true);
}

#[test]
fn refused_archive_from_search() {
    exercise_history(Entry::Search, true);
}

#[test]
fn refused_archive_at_launch() {
    exercise_history(Entry::Launch, true);
}

fn exercise_history(entry: Entry, refuse_archived_pages: bool) {
    const NOTICE: &str = "This chat is archived. Its messages can't be read here yet.";
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let runtime = app.runtime();
    let (stream, relay) = tokio::io::duplex(65536);
    let calls = Arc::new(std::sync::Mutex::new(TabCalls {
        no_approvals: true,
        archived_first: entry != Entry::List,
        refuse_archived_pages,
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
        .unwrap(),
    );
    let guard = ShutdownGuard::monitor(&runtime, transport.clone(), driver);
    assert!(runtime.block_on(transport.refresh_sessions()));
    let initial = if entry == Entry::Search {
        SECOND
    } else {
        FIRST
    };
    assert!(runtime.block_on(transport.open_session(initial)));
    let target = transport.with_driving_core(|core| {
        let agstui_driving_core::SessionListViewState::Loaded { sessions, .. } =
            core.session_list()
        else {
            panic!()
        };
        agentstudio_gateway_contract::session_contract::SessionRef {
            session_id: FIRST.into(),
            endpoint: sessions
                .iter()
                .find(|s| s.session_id == FIRST)
                .unwrap()
                .endpoint
                .clone()
                .unwrap(),
        }
    });
    let done = Rc::new(Cell::new(false));
    let finished = done.clone();
    app.set_timeout(WATCHDOG, |cx| {
        eprintln!("{}", cx.app().capture().unwrap().text());
        cx.quit();
    });
    let resume = crate::resume_report::ResumeReport::new(transport.clone(), None, None);
    let observed = calls.clone();
    let source = transport.clone();
    run_shell(
        &app,
        transport,
        clock,
        Route::Session { id: initial.into() },
        resume,
        &guard,
        |ui| {
            let weak = ui.weak();
            let mut phase = if entry == Entry::Launch { 6 } else { 0 };
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                if refuse_archived_pages && phase >= 6 {
                    assert!(
                        !text.contains("Try again") && !text.contains("Reconnect"),
                        "{text}"
                    );
                    assert!(!text.contains("This match could not be opened"), "{text}");
                    assert_eq!(source.lost_at_ms(), None);
                }
                match phase {
                    0 if text.contains(&format!("Transcript {initial}"))
                        && ui.local.catalog_ready() =>
                    {
                        phase = match entry {
                            Entry::List => {
                                cx.app().defer(|cx| submit(cx.app(), "/archive"));
                                1
                            }
                            Entry::Search => {
                                let target = target.clone();
                                cx.app().defer(move |_| {
                                    crate::desktop_actions::exercise_action(
                                        &ui,
                                        PluginAction::Around {
                                            target,
                                            hit: SearchHitRef {
                                                history_id: "book".into(),
                                                item_id: "m1".into(),
                                                place: DecimalPosition(1),
                                                revision: DecimalPosition(1),
                                            },
                                        },
                                    )
                                });
                                6
                            }
                            Entry::Tab => {
                                cx.app().defer(move |_| ui.show_session(SECOND.into()));
                                5
                            }
                            Entry::Launch => 6,
                        };
                    }
                    1 if text.contains("Archive this chat?") => {
                        phase = 2;
                        cx.app().defer(|cx| submit(cx.app(), ""));
                    }
                    2 if matches!(&*ui.route(), Route::Home) && text.contains("Archived.") => {
                        phase = 3;
                        cx.app().defer(|cx| submit(cx.app(), "/sessions"));
                    }
                    3 if text.contains("Show archived") => {
                        phase = 4;
                        cx.app()
                            .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "Show archived"));
                    }
                    4 if text.contains("Hide archived") && text.contains("ended") => {
                        phase = 6;
                        cx.app().defer(|cx| submit(cx.app(), ""));
                    }
                    5 if text.contains("Transcript ses_two") => {
                        phase = 6;
                        cx.app().defer(move |_| ui.show_session(FIRST.into()));
                    }
                    6 if refuse_archived_pages
                        && entry == Entry::Search
                        && ui
                            .toasts
                            .current()
                            .is_some_and(|toast| toast.message == NOTICE) =>
                    {
                        phase = 9;
                        cx.app().defer(move |_| ui.toasts.dismiss());
                    }
                    6 | 9
                        if text.contains(if refuse_archived_pages {
                            NOTICE
                        } else {
                            "Transcript ses_one"
                        }) && (!refuse_archived_pages
                            || entry != Entry::Search
                            || phase == 9)
                            && matches!(&*ui.route(),Route::Session{id} if id.as_str()==FIRST)
                            && (entry != Entry::Search
                                || observed
                                    .lock()
                                    .unwrap()
                                    .pages
                                    .iter()
                                    .filter(|id| *id == FIRST)
                                    .count()
                                    >= 2) =>
                    {
                        let info = source.focused_info(FIRST).unwrap();
                        assert!(info.title.is_some_and(|name| !name.is_empty()));
                        assert_eq!(source.session_machine(FIRST).as_deref(), Some("desktop"));
                        phase = 7;
                        cx.app().defer(|cx| submit(cx.app(), "keep this draft"));
                    }
                    7 if text.contains("This session is archived.")
                        && text.contains("keep this draft") =>
                    {
                        assert_eq!(
                            ui.textarea.borrow().as_ref().unwrap().text(),
                            "keep this draft"
                        );
                        if refuse_archived_pages {
                            phase = 10;
                            cx.app().defer(move |_| ui.show_session(SECOND.into()));
                            return;
                        }
                        phase = 8;
                        cx.app().defer(move |cx| {
                            ui.keymap.dispatch("agent.list", None);
                            assert!(!ui.dialogs.is_open());
                            cx.app()
                                .dispatch(Event::Paste("data:image/png;base64,YWJj".into()));
                            assert_eq!(
                                ui.textarea.borrow().as_ref().unwrap().text(),
                                "keep this draft"
                            );
                            ui.keymap.dispatch("prompt.clear", None);
                            submit(cx.app(), "/diff this file");
                        });
                    }
                    8 if text.contains("This session is archived.")
                        && text.contains("/diff this file") =>
                    {
                        assert_eq!(
                            ui.textarea.borrow().as_ref().unwrap().text(),
                            "/diff this file"
                        );
                        finished.set(true);
                        cx.quit();
                    }
                    10 if text.contains("Transcript ses_two") && ui.local.catalog_ready() => {
                        phase = 11;
                        cx.app().defer(|cx| submit(cx.app(), "send here"));
                    }
                    11 if observed
                        .lock()
                        .unwrap()
                        .actions
                        .last()
                        .is_some_and(|a| a["kind"] == "autoPrompt") =>
                    {
                        finished.set(true);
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
    assert!(done.get(), "{calls:?}");
    assert_eq!(
        calls.actions.len(),
        usize::from(entry == Entry::List) + usize::from(refuse_archived_pages)
    );
    if refuse_archived_pages {
        assert_eq!(calls.action_targets.last().unwrap(), SECOND);
        assert!(
            calls
                .actions
                .last()
                .unwrap()
                .to_string()
                .contains("send here")
        );
        assert!(
            calls.observations.iter().filter(|id| *id == FIRST).count()
                <= usize::from(entry == Entry::List)
        );
    }
    if entry != Entry::List {
        assert!(
            !calls.observations.iter().any(|id| id == FIRST),
            "{calls:?}"
        );
    }
}
