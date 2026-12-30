//! Hold the actual create reply while the mounted OpenCode editor accepts more input.
use super::super::dialog_input::{shell_at, type_text};
use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};
use tokio::sync::oneshot;

fn created(index: usize) -> String {
    format!("ses_created_{index}")
}

pub(in super::super) fn reply(calls: &mut TabCalls, name: &str, args: &Value) -> Option<Value> {
    let peer = calls.home.as_mut().filter(|p| p.order == Order::Handover)?;
    let endpoint =
        json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"});
    let id = args["target"]["sessionId"].as_str().unwrap_or_default();
    eprintln!("{name} {id}");
    Some(match name {
        "session_list" => {
            let mut ids = vec![FIRST.to_owned()];
            ids.extend((1..=peer.creates.len()).map(created));
            if calls.actions.iter().any(|a| a["kind"] == "forkSession") {
                ids.push(SECOND.into());
            }
            json!({"sessions":ids.iter().map(|id|json!({"sessionId":id,"machineId":WORKSPACE,"workspaceId":WORKSPACE,"title":id,"endpoint":endpoint})).collect::<Vec<_>>()})
        }
        "session_activity" => {
            let Some(targets) = args["targets"].as_array() else {
                panic!("activity request omitted its targets")
            };
            json!({"rows":targets.iter().map(|t|json!({"target":t,"activity":{"state":"idle"}})).collect::<Vec<_>>()})
        }
        "session_start_options" => {
            let mut options = peer.reply(name, args)?;
            options["agents"][0]["endpoint"] = endpoint;
            options
        }
        "session_capabilities" => {
            let mut caps = peer.reply(name, args)?;
            caps["agentProgram"] = "claude".into();
            caps
        }
        "session_create" => {
            assert_eq!(args["endpoint"], endpoint);
            peer.creates.push(args.clone());
            json!({"status":"created","target":{"endpoint":endpoint,"sessionId":created(peer.creates.len())},"centralSessionId":args["operationId"],"providerEndpoint":endpoint})
        }
        "session_command_submit" => {
            let req = &args["request"];
            let action = &req["action"];
            calls.actions.push(action.clone());
            calls.action_targets.push(id.into());
            let ending = match action["kind"].as_str().unwrap_or_default() {
                "autoPrompt" => {
                    peer.prompts.push(args.clone());
                    json!({"kind":"received"})
                }
                "forkSession" => json!({"kind":"forked","child":{"sessionId":SECOND}}),
                "renameSession" => json!({"kind":"renamed","title":action["title"]}),
                other => panic!("unexpected action {other}"),
            };
            json!({"commandId":req["requestId"],"outcome":{"kind":"onRecord","receipt":calls.actions.len()},"routerReply":{"kind":"answered","ending":ending}})
        }
        "session_read_page" if id.starts_with("ses_created_") => {
            calls.pages.push(id.into());
            assert!(peer.prompts.iter().any(|p| p["target"]["sessionId"] == id));
            let item = json!({"id":"m1","order":"1","firstSeenAtMs":10,"body":{"kind":"assistant","group":{"id":"g1","order":"1"},"body":{"kind":"message","text":{"text":format!("Answer for {id}"),"cut":false}}}});
            json!({"kind":"ok","target":args["target"],"page":{"asOf":{"kind":"savedHistory","historyId":"book","event":"1"},"pinId":"pin","messages":[{"items":[item]}],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}})
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum During {
    Idle,
    Draft(u32),
    Send,
    Away,
    Actions,
}
fn journey(from_home: bool, history: Vec<During>) {
    let script = TabCalls {
        home: Some(StartPeer {
            order: Order::Handover,
            creates: vec![],
            prompts: vec![],
            uploads: 0,
        }),
        no_approvals: true,
        ..Default::default()
    };
    let route = if from_home {
        Route::Home
    } else {
        Route::Session { id: FIRST.into() }
    };
    shell_at(script, route, move |ui, source, calls, _| {
        let window = ui.weak();
        let mut index = 0;
        let mut phase = if from_home { 9 } else { 0 };
        let mut resume = None;
        let blocked = Rc::new(Cell::new(false));
        let mut prior = Vec::new();
        let mut tab_index = 0;
        let mut alias = None;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            let screen = frame.text();
            let tabs = ui.tabs.open_ids(&ui);
            let current = ui.tabs.current(&ui);
            let id = created(index + 1);
            let step = history[index];
            if (2..=5).contains(&phase) {
                assert!(
                    tabs.len() <= prior.len() + 1,
                    "duplicate tabs {tabs:?} {screen}"
                );
                if let Some(alias) = &alias {
                    assert_eq!(
                        tabs.len(),
                        prior.len() + 1,
                        "missing tab at {phase} {tabs:?} {screen}"
                    );
                    assert!(
                        tabs[tab_index] == *alias || tabs[tab_index] == id,
                        "changed position {tabs:?}"
                    );
                }
            }
            if let During::Draft(cursor) = step
                && phase == 4
            {
                assert_eq!(
                    editor_state(&ui),
                    Some(("later".into(), cursor)),
                    "draft jumped {screen}"
                );
            }
            match phase {
                9 if ui.dialogs.is_open() => {
                    phase = 1;
                    cx.app().defer(move |_| ui.dialogs.clear());
                }
                0 if screen.contains("Transcript ses_one") && ui.local.catalog_ready() => {
                    phase = 1;
                    cx.app().defer(move |_| {
                        ui.keymap.dispatch("session.new", None);
                    });
                }
                1 if matches!(&*ui.route(), Route::Home)
                    && screen.contains("Claude · Auto")
                    && ui.local.catalog_ready() =>
                {
                    prior = tabs;
                    let (started, seen) = oneshot::channel();
                    let (answer, wait) = oneshot::channel();
                    calls.lock().unwrap().hold_create = Some((started, wait));
                    resume = Some(answer);
                    let ready = blocked.clone();
                    ready.set(false);
                    ui.app.spawn(seen, move |cx, r| {
                        r.unwrap();
                        ready.set(true);
                        cx.app().request_redraw();
                    });
                    let text = format!("hello {}", index + 1);
                    phase = 2;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), &text);
                        ui.keymap.dispatch("prompt.submit", None);
                    });
                }
                2 if blocked.get() && current.is_some() => {
                    let local = current.unwrap();
                    eprintln!("alias={local} before {prior:?} during {tabs:?}");
                    assert!(!prior.contains(&local));
                    tab_index = tabs.iter().position(|t| *t == local).unwrap();
                    alias = Some(local);
                    phase = 3;
                    cx.app().defer(move |cx| {
                        match step {
                            During::Draft(cursor) => {
                                type_text(cx.app(), "later");
                                ui.textarea
                                    .borrow()
                                    .as_ref()
                                    .unwrap()
                                    .set_cursor_offset(cursor);
                            }
                            During::Send => {
                                type_text(cx.app(), "another");
                                ui.keymap.dispatch("prompt.submit", None);
                            }
                            During::Away => ui.show_session(FIRST.into()),
                            _ => {}
                        }
                        cx.app().request_redraw();
                    });
                }
                3 => {
                    if step == During::Away {
                        assert_eq!(current.as_deref(), Some(FIRST));
                    }
                    if step == During::Send {
                        assert_eq!(editor_state(&ui).unwrap().0, "");
                    }
                    phase = 4;
                    resume.take().unwrap().send(()).unwrap();
                    cx.app().request_redraw();
                }
                4 if step == During::Away => {
                    assert_eq!(current.as_deref(), Some(FIRST), "background stole focus");
                    if tabs.contains(&id) && source.focused_info(FIRST).is_some() {
                        phase = 5;
                        cx.app().defer(move |_| ui.show_session(id.into()));
                    }
                }
                4 | 5
                    if screen.contains(&format!("Answer for {id}")) && ui.local.catalog_ready() =>
                {
                    assert_eq!(current.as_ref(), Some(&id));
                    let mut expected = prior.clone();
                    expected.insert(tab_index, id.clone());
                    assert_eq!(tabs, expected);
                    let peer = calls.lock().unwrap();
                    if peer.observations.last() != Some(&id) {
                        cx.app().request_redraw();
                        return;
                    }
                    assert!(peer.pages.contains(&id));
                    assert_eq!(peer.home.as_ref().unwrap().creates.len(), index + 1);
                    let texts: Vec<_> = peer
                        .home
                        .as_ref()
                        .unwrap()
                        .prompts
                        .iter()
                        .filter(|p| p["target"]["sessionId"] == id)
                        .map(|p| p["request"]["action"]["parts"][0]["text"].as_str().unwrap())
                        .collect();
                    let mut expected = vec![format!("hello {}", index + 1)];
                    if step == During::Send {
                        expected.push("another".into());
                        if texts.len() < 2 {
                            cx.app().request_redraw();
                            return;
                        }
                    }
                    assert_eq!(texts, expected);
                    assert_eq!(
                        peer.home.as_ref().unwrap().prompts.len(),
                        index
                            + 1
                            + history[..=index]
                                .iter()
                                .filter(|s| **s == During::Send)
                                .count()
                    );
                    drop(peer);
                    if step == During::Actions {
                        phase = 6;
                        cx.app().defer(move |cx| {
                            type_text(cx.app(), "/rename renamed");
                            ui.keymap.dispatch("prompt.submit", None);
                        });
                    } else if index + 1 == history.len() {
                        cx.quit();
                    } else {
                        index += 1;
                        phase = 1;
                        alias = None;
                        cx.app().defer(move |_| {
                            ui.keymap.dispatch("session.new", None);
                        });
                    }
                }
                6 if calls
                    .lock()
                    .unwrap()
                    .actions
                    .iter()
                    .any(|a| a["kind"] == "renameSession") =>
                {
                    phase = 7;
                    cx.app().defer(move |cx| {
                        type_text(cx.app(), "/fork");
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                    });
                }
                7 if screen.contains("Create a new session") => {
                    phase = 8;
                    cx.app().defer(|cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                    });
                }
                8 if calls
                    .lock()
                    .unwrap()
                    .actions
                    .iter()
                    .any(|a| a["kind"] == "forkSession") =>
                {
                    let peer = calls.lock().unwrap();
                    assert_eq!(peer.action_targets, [id.clone(), id.clone(), id]);
                    assert_eq!(peer.actions[1]["title"], "renamed");
                    cx.quit();
                }
                _ => {}
            }
        });
    });
}

#[test]
fn new_chat_beside_existing_chat() {
    journey(false, vec![During::Idle]);
}
#[test]
fn draft_and_cursor_survive_creation() {
    journey(false, vec![During::Draft(2)]);
}
#[test]
fn second_prompt_during_creation() {
    journey(false, vec![During::Send]);
}
#[test]
fn return_to_created_background_chat() {
    journey(false, vec![During::Away]);
}
#[test]
fn three_successive_creations() {
    journey(false, vec![During::Idle; 3]);
}
#[test]
fn rename_and_fork_use_created_target() {
    journey(false, vec![During::Actions]);
}
#[test]
fn first_chat_from_home() {
    journey(true, vec![During::Idle]);
}

#[test]
fn generated_home_navigation_watches_each_created_tab() {
    let mut reached = ReachTracker::new(&["draft", "submit", "return"]);
    Hegel::new(|case| {
        let cursor = case.draw(draw::integers::<u32>().max_value(5));
        let mut steps = [During::Draft(cursor), During::Send, During::Away];
        steps.rotate_left(case.draw(draw::integers::<usize>().max_value(2)));
        journey(false, steps.to_vec());
        for step in steps {
            reached.mark(match step {
                During::Draft(_) => "draft",
                During::Send => "submit",
                During::Away => "return",
                During::Idle | During::Actions => panic!("unexpected history step {step:?}"),
            });
        }
    })
    .settings(campaign_settings("Home handover", 8))
    .run();
    reached.assert_all_reached();
}
