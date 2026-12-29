use super::super::dialog_input::{shell_at, type_text};
use super::*;
use crate::home_submit::{ENDINGS, HomeEnd};
use tokio::sync::oneshot;

pub(super) fn peer(order: Order) -> TabCalls {
    TabCalls {
        no_approvals: true,
        home: Some(StartPeer {
            order,
            creates: vec![],
            prompts: vec![],
            uploads: 0,
        }),
        ..Default::default()
    }
}

#[test]
fn pending_list_does_not_consume_the_agent_switch() {
    shell_at(peer(Order::Explicit), Route::Home, |ui, source, _, _| {
        let window = ui.weak();
        let mut picked = false;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            if !picked && ui.dialogs.is_open() {
                cx.app().defer(move |_| ui.dialogs.clear());
            } else if !picked
                && ui.local.catalog_ready()
                && source.start_folder().is_some()
                && ui.local.models(|rows| rows.iter().any(|m| m.id == "opus"))
            {
                picked = true;
                let source = source.clone();
                cx.app().defer(move |_| {
                    ui.local.set_agent("Claude · Code");
                    let mut model = ui.local.current().unwrap();
                    model.model_id = "opus".into();
                    ui.local.toggle_favorite(&model);
                    ui.keymap.dispatch("model.cycle_favorite", None);
                    ui.keymap.dispatch("variant.cycle", None);
                    ui.keymap.dispatch("variant.cycle", None);
                    source.retry_home_catalog();
                    assert_eq!(source.home_offers_agent("Claude · Plan"), None);
                    ui.local.set_agent("Claude · Plan");
                    assert_eq!(ui.local.current().unwrap().model_id, "opus");
                    assert_eq!(ui.local.variant().as_deref(), Some("high"));
                });
            } else if picked && frame.text().contains("Claude · Plan") {
                assert!(frame.text().contains("Opus"), "{}", frame.text());
                cx.quit();
            }
        });
    });
}

#[test]
fn model_dialog_only_lists_the_active_program() {
    shell_at(peer(Order::Mismatch), Route::Home, |ui, _, _, _| {
        let window = ui.weak();
        let mut opened = false;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            let screen = frame.text();
            if opened && screen.contains("Sonnet") {
                assert!(!screen.contains("Cursor pick"), "{screen}");
                cx.quit();
            } else if !opened && ui.dialogs.is_open() {
                cx.app().defer(move |_| ui.dialogs.clear());
            } else if !opened && ui.local.catalog_ready() && screen.contains("Claude · Auto") {
                opened = true;
                cx.app().defer(move |_| {
                    ui.keymap.dispatch("model.list", None);
                });
            }
        });
    });
}

#[test]
fn double_enter_before_first_options_sends_once_to_first_folder() {
    before_options(2, EarlyAction::Send);
}

#[test]
fn append_while_waiting() {
    before_options(1, EarlyAction::Append);
}
#[test]
fn undo_while_waiting() {
    before_options(1, EarlyAction::Undo);
}
#[test]
fn remount_while_waiting() {
    before_options(1, EarlyAction::Remount);
}
#[test]
fn paste_while_waiting() {
    before_options(1, EarlyAction::Paste);
}
#[test]
fn unchanged_refresh_while_waiting() {
    before_options(1, EarlyAction::Refresh);
}

#[test]
fn start_picker_owns_enter() {
    ENDINGS.take();
    shell_at(peer(Order::Picker(1)), Route::Home, |ui, _, calls, _| {
        let owner = ui.weak();
        let mut selected = false;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = owner.upgrade().unwrap();
            if !selected && ui.dialogs.is_open() && frame.text().contains("Notebook 0") {
                selected = true;
                cx.app().defer(|cx| {
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                });
            } else if selected && !ui.dialogs.is_open() {
                assert!(ENDINGS.take().is_empty());
                let calls = calls.lock().unwrap();
                let peer = calls.home.as_ref().unwrap();
                assert!(peer.prompts.is_empty() && peer.creates.is_empty());
                cx.quit();
            }
        });
    });
}
#[derive(Clone, Copy)]
enum EarlyAction {
    Send,
    Edit,
    Append,
    Undo,
    Remount,
    Paste,
    Refresh,
    Timeout,
    Refused,
}

#[test]
fn generated_early_enter_endings() {
    use agentstudio_test_support::{ReachTracker, campaign_settings};
    use hegel::{Hegel, generators as draw};
    let mut reach = ReachTracker::new(&[
        "sent", "edit", "append", "undo", "remount", "paste", "timeout", "refused",
    ]);
    Hegel::new(|case| {
        let count = case.draw(draw::integers::<usize>().min_value(1).max_value(3));
        let mut actions = [
            (EarlyAction::Send, "sent"),
            (EarlyAction::Edit, "edit"),
            (EarlyAction::Append, "append"),
            (EarlyAction::Undo, "undo"),
            (EarlyAction::Remount, "remount"),
            (EarlyAction::Paste, "paste"),
            (EarlyAction::Timeout, "timeout"),
            (EarlyAction::Refused, "refused"),
        ];
        actions.rotate_left(case.draw(draw::integers::<usize>().max_value(7)));
        for (action, name) in actions {
            before_options(count, action);
            reach.mark(name);
        }
    })
    .settings(campaign_settings("Home Enter before options", 5))
    .run();
    reach.assert_all_reached();
}

fn before_options(count: usize, action: EarlyAction) {
    let (started, seen) = oneshot::channel();
    let (answer, wait) = oneshot::channel();
    let mut script = peer(if matches!(action, EarlyAction::Refused) {
        Order::Refused
    } else {
        Order::Late
    });
    script.hold_options = Some((started, wait));
    shell_at(script, Route::Home, move |ui, source, calls, clock| {
        let window = ui.weak();
        ENDINGS.take();
        let mut answer = Some(answer);
        let mut phase = 0;
        let ready = Rc::new(Cell::new(false));
        let arrived = ready.clone();
        ui.app.spawn(seen, move |cx, result| {
            result.unwrap();
            arrived.set(true);
            cx.app().request_redraw();
        });
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            let screen = frame.text();
            match phase {
                0 if ui.dialogs.is_open() => {
                    cx.app().defer(move |_| ui.dialogs.clear());
                }
                0 if editor_state(&ui).is_some() && ready.get() => {
                    phase = 1;
                    cx.app().defer(move |cx| {
                        if matches!(action, EarlyAction::Paste) { cx.app().dispatch(Event::Paste("go".into())); } else { type_text(cx.app(), "go"); }
                        for _ in 0..count {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        }
                    });
                }
                1 => {
                    assert!(screen.contains("Waiting for"), "{screen}");
                    phase = 2;
                    match action {
                        EarlyAction::Refresh => {
                            let source = source.clone();
                            let release = answer.take().unwrap();
                            ready.set(false);
                            let refreshed = ready.clone();
                            ui.app.spawn(async move {
                                let (ok, ()) = tokio::join!(biased; source.refresh_sessions(), async { release.send(()).unwrap() });
                                ok
                            }, move |cx, ok| {
                                assert!(ok);
                                refreshed.set(true);
                                cx.app().request_redraw();
                            });
                        }
                        EarlyAction::Timeout => clock.advance(std::time::Duration::from_secs(15)),
                        EarlyAction::Edit | EarlyAction::Append | EarlyAction::Undo | EarlyAction::Remount => {
                            let answer = answer.take().unwrap();
                            cx.app().defer(move |cx| {
                                let epoch = crate::composer_navigation::edit_epoch(&ui);
                                match action {
                                    EarlyAction::Remount => {ui.navigate(Route::Home);}
                                    EarlyAction::Edit => cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("backspace").unwrap())),
                                    EarlyAction::Undo => {
                                        type_text(cx.app(), "x");
                                        cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("backspace").unwrap()));
                                        assert_ne!(epoch, crate::composer_navigation::edit_epoch(&ui));
                                        assert_eq!(editor_state(&ui).unwrap().0,"go");
                                    }
                                    _ => type_text(cx.app(), "xyz"),
                                }
                                answer.send(()).unwrap();
                            });
                        }
                        _ => answer.take().unwrap().send(()).unwrap(),
                    }
                }
                2 if matches!(action, EarlyAction::Edit | EarlyAction::Timeout | EarlyAction::Refused) && !screen.contains("Waiting for") => {
                    let expected = match action {
                        EarlyAction::Edit => "g",
                        EarlyAction::Refused if screen.contains("Only the owner") => "go",
                        EarlyAction::Timeout if screen.contains("didn't answer") => "go",
                        _ => return,
                    };
                    assert_eq!(editor_state(&ui).unwrap().0, expected);
                    let events = ENDINGS.with_borrow(Clone::clone);
                    if events.len() < count {
                        cx.app().request_redraw();
                        return;
                    }
                    assert_eq!(events.len(), count);
                    assert!(events[..count-1].iter().all(|event| *event == HomeEnd::Replaced));
                    match action {
                        EarlyAction::Edit => assert_eq!(events.last(), Some(&HomeEnd::Refused("Not sent: the text changed. Press Enter again.".into()))),
                        _ => assert!(matches!(events.last(), Some(HomeEnd::Refused(reason)) if !reason.is_empty())),
                    }
                    let calls = calls.lock().unwrap();
                    let peer = calls.home.as_ref().unwrap();
                    assert!(peer.creates.is_empty() && peer.prompts.is_empty());
                    cx.quit();
                }
                2 if ready.get() && screen.contains("Transcript ses_two") => {
                    let calls = calls.lock().unwrap();
                    let peer = calls.home.as_ref().unwrap();
                    assert_eq!(peer.creates.len(), 1);
                    let mut outcomes = vec![HomeEnd::Replaced; count - 1];
                    outcomes.push(HomeEnd::Sent);
                    assert_eq!(ENDINGS.take(), outcomes);
                    assert_eq!(peer.creates[0]["workingDirectory"], "/demo");
                    assert_eq!(peer.creates[0]["workspaceId"], WORKSPACE);
                    assert_eq!(peer.creates[0]["agentProgram"], "claude");
                    assert_eq!(peer.prompts.len(), 1);
                    assert_eq!(peer.prompts[0]["request"]["action"]["parts"][0]["text"], "go");
                    assert_eq!(editor_state(&ui).unwrap().0, if matches!(action, EarlyAction::Append) {"xyz"} else {""});
                    cx.quit();
                }
                _ => {}
            }
        });
    });
}

pub(super) fn choose_model(ui: &opencode_tui::Tui, order: Order) {
    if order == Order::Mismatch {
        ui.local.set_agent("Claude · Auto");
        let mut choice = ui.local.current().unwrap();
        choice.provider_id = "cursor".into();
        choice.model_id = "cursor-pick".into();
        ui.local.set(&choice, false);
        assert_eq!(
            ui.local.current().unwrap().provider_id,
            "claude",
            "the footer must never expose the incompatible model"
        );
    } else if order == Order::Explicit {
        let mut choice = ui.local.current().unwrap();
        choice.model_id = "opus".into();
        ui.local.set_agent("Claude · Code");
        ui.local.toggle_favorite(&choice);
        ui.keymap.dispatch("model.cycle_favorite", None);
        ui.keymap.dispatch("variant.cycle", None);
        ui.keymap.dispatch("variant.cycle", None);
        ui.local.set_agent("Claude · Plan");
        let now = ui.local.selection().unwrap();
        assert_eq!(now.model.model_id, "opus");
        assert_eq!(now.variant.as_deref(), Some("high"));
    }
}

pub(super) fn two_macs(endpoint: Value) -> Value {
    let other = json!({"endpointId":"antigravity-local","serviceId":"00000000-0000-0000-0000-000000000002"});
    let rows = [FIRST,SECOND].map(|id|json!({"sessionId":id,"machineId":WORKSPACE,"workspaceId":WORKSPACE,"title":id,"endpoint":endpoint}));
    json!({"sessions":rows,"machines":[
        {"machineId":OTHER,"thisMac":true,"reachable":true,"endpoints":[other]},
        {"machineId":WORKSPACE,"thisMac":false,"reachable":true,"endpoints":[other,endpoint]}
    ],"workspaces":[{"machineId":WORKSPACE,"workspaceId":WORKSPACE},{"machineId":OTHER,"workspaceId":OTHER}]})
}

#[test]
fn generated_program_changes_keep_the_shown_offer() {
    use agentstudio_test_support::{ReachTracker, campaign_settings};
    use hegel::{Hegel, generators as draw};
    let mut reach = ReachTracker::new(&["claude", "antigravity"]);
    Hegel::new(|case| {
        let turns = case.draw(draw::integers::<usize>().min_value(2).max_value(5));
        let count = case.draw(draw::integers::<usize>().min_value(1).max_value(2));
        for end in [turns, turns + 1] {
            let expected = if end % 2 == 0 {
                "claude"
            } else {
                "antigravity"
            };
            program_history(end, count, expected, false);
            reach.mark(expected);
        }
    })
    .settings(campaign_settings("Home agent changes", 6))
    .run();
    reach.assert_all_reached();
}

#[test]
fn program_cycle_across_first_folder() {
    program_history(2, 1, "claude", true);
}
fn program_history(turns: usize, count: usize, expected: &'static str, remount: bool) {
    ENDINGS.take();
    shell_at(
        peer(Order::Programs(false)),
        Route::Home,
        move |ui, source, calls, _| {
            let window = ui.weak();
            let mut phase = 0;
            let mut step = 0;
            let refreshed = Rc::new(Cell::new(false));
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                if !matches!(&*ui.route(), Route::Home) {
                    if screen.contains("Transcript ses_two") {
                        let calls = calls.lock().unwrap();
                        let peer = calls.home.as_ref().unwrap();
                        assert_eq!(peer.creates.len(), 1);
                        assert_eq!(peer.prompts.len(), 1);
                        let mut outcomes = vec![HomeEnd::Replaced; count - 1];
                        outcomes.push(HomeEnd::Sent);
                        assert_eq!(ENDINGS.take(), outcomes);
                        assert_eq!(
                            peer.prompts[0]["request"]["action"]["parts"][0]["text"],
                            "go"
                        );
                        let args = &peer.creates[0];
                        assert_eq!(args["agentProgram"], expected);
                        assert_eq!(
                            args["model"],
                            if expected == "claude" {
                                "opus"
                            } else {
                                "gemini"
                            }
                        );
                        assert_eq!(args["targetMachineId"], WORKSPACE);
                        assert_eq!(args["workspaceId"], WORKSPACE);
                        assert_eq!(args["workingDirectory"], "/demo");
                        cx.quit();
                    }
                    return;
                }
                assert!(!screen.contains("Antigravity · Auto · Opus"), "{screen}");
                assert!(!screen.contains("Claude · Auto · Gemini"), "{screen}");
                match phase {
                    0 if ui.dialogs.is_open() => {
                        cx.app().defer(move |_| ui.dialogs.clear());
                    }
                    0 if screen.contains("Claude · Auto")
                        && ui.local.catalog_ready()
                        && source.start_folder().is_some() =>
                    {
                        phase = 1;
                        let transport = source.clone();
                        cx.app().defer(move |_| {
                            if remount {
                                let mut launch = opencode_tui::features::location::active(&ui);
                                launch.directory =
                                    agstui_opencode_transport::UNREPORTED_FOLDER.into();
                                opencode_tui::features::location::navigate_home(
                                    &ui,
                                    Some(transport.record_home(launch)),
                                );
                            }
                            let mut model = ui.local.current().unwrap();
                            model.model_id = "opus".into();
                            ui.local.toggle_favorite(&model);
                            ui.keymap.dispatch("model.cycle_favorite", None);
                            if remount {
                                assert_eq!(ui.local.current().unwrap().model_id, "opus");
                                crate::shell_assembly::home_location(&ui, &transport);
                            }
                        });
                    }
                    1 if screen.contains(if step % 2 == 0 { "Opus" } else { "Gemini" }) => {
                        if step < turns {
                            step += 1;
                            let first = step == 1;
                            cx.app().defer(move |_| {
                                ui.keymap.dispatch("agent.cycle", None);
                                if first {
                                    let mut model = ui.local.current().unwrap();
                                    assert_eq!(model.provider_id, "antigravity");
                                    model.model_id = "gemini".into();
                                    ui.local.toggle_favorite(&model);
                                    ui.keymap.dispatch("model.cycle_favorite", None);
                                }
                            });
                        } else {
                            phase = 2;
                            calls.lock().unwrap().home.as_mut().unwrap().order =
                                Order::Programs(true);
                            let client = source.clone();
                            let done = refreshed.clone();
                            ui.app.spawn(
                                async move { client.refresh_sessions().await },
                                move |cx, ok| {
                                    assert!(ok);
                                    done.set(true);
                                    cx.app().request_redraw();
                                },
                            );
                        }
                    }
                    2 if refreshed.get() => {
                        phase = 3;
                        assert_eq!(ui.local.current().unwrap().provider_id, expected);
                        cx.app().defer(move |cx| {
                            if turns.is_multiple_of(2) {
                                cx.app().dispatch(Event::Paste("go".into()));
                            } else {
                                type_text(cx.app(), "go");
                            }
                            for _ in 0..count {
                                cx.app().dispatch(Event::Key(
                                    KeyEvent::from_shortcut("enter").unwrap(),
                                ));
                            }
                        });
                    }
                    _ => {}
                }
            });
        },
    );
}

#[test]
fn carry_into_an_occupied_chat_keeps_order_and_caret() {
    carry_case(false, false);
}
#[test]
fn missing_chat_editor_keeps_continuation_until_mount() {
    carry_case(true, false);
}
#[test]
fn recovery_normalized_prefix_only_once() {
    carry_case(false, true);
}
fn carry_case(missing: bool, odd: bool) {
    super::super::dialog_input::shell(
        TabCalls {
            no_approvals: true,
            ..Default::default()
        },
        move |ui, source, _, _| {
            let weak = ui.weak();
            let mut scheduled = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                if scheduled
                    || ui.textarea.borrow().is_none()
                    || !frame.text().contains("Transcript ses_one")
                    || (odd && !ui.local.catalog_ready())
                {
                    return;
                }
                scheduled = true;
                let source = source.clone();
                cx.app().defer(move |cx| {
                    let field = ui.textarea.borrow().clone().unwrap();
                    field.insert("!");
                    if odd {
                        field.set_cursor_offset(0);
                    }
                    if missing {
                        ui.textarea.borrow_mut().take();
                    }
                    crate::prompt_delivery::carry_typing(
                        &ui,
                        source.clone(),
                        FIRST,
                        "first".into(),
                        if odd {
                            "a\r\nb".into()
                        } else {
                            " second".into()
                        },
                    );
                    if odd {
                        assert_eq!(source.waiting_writing(Some(FIRST)).unwrap().text, "a\r\nb");
                    }
                    cx.app().defer(move |cx| {
                        if missing {
                            assert_eq!(
                                source.waiting_writing(Some(FIRST)).unwrap().text,
                                " second"
                            );
                            ui.textarea.replace(Some(field));
                            crate::chat_recovery::restore_available(&ui, &source);
                        }
                        crate::chat_recovery::restore_available(&ui, &source);
                        assert!(source.waiting_writing(Some(FIRST)).is_none());
                        if odd {
                            assert_eq!(editor_state(&ui), Some(("a\nb!".into(), 3)));
                            cx.quit();
                            return;
                        }
                        assert_eq!(editor_state(&ui), Some((" second!".into(), 8)));
                        cx.quit();
                    });
                });
            });
        },
    );
}

#[path = "home_choice_test.rs"]
mod home_choice;

#[path = "prompt_reason_test.rs"]
mod prompt_reason;
