//! Exercise successive complete and incomplete Home lists through the real picker.
use super::*;
use agentstudio_test_support::{ReachTracker, campaign_settings};
use hegel::{Hegel, generators as draw};

#[test]
fn absent_model_returns_after_folder_and_agent_notifications() {
    history(2, true, true);
}

#[test]
fn generated_home_choices_follow_the_last_pick() {
    let mut reach = ReachTracker::new(&["fallback", "restored", "folder", "cycle", "repeat"]);
    Hegel::new(|case| {
        let count = case.draw(draw::integers::<usize>().min_value(1).max_value(3));
        let folder = case.draw(draw::booleans());
        for returns in [false, true] {
            history(count, folder, returns);
            reach.mark(if returns { "restored" } else { "fallback" });
            reach.mark("cycle");
            if folder {
                reach.mark("folder");
            }
            if count > 1 {
                reach.mark("repeat");
            }
        }
    })
    .settings(campaign_settings("Home model availability", 8))
    .run();
    reach.assert_all_reached();
}

fn history(count: usize, folder: bool, returns: bool) {
    shell_at(
        peer(Order::Explicit),
        Route::Home,
        move |ui, source, calls, _| {
            let window = ui.weak();
            let mut phase = 0;
            let mut remaining = count;
            let ready = Rc::new(Cell::new(false));
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                match phase {
                    0 if ui.dialogs.is_open() => cx.app().defer(move |_| ui.dialogs.clear()),
                    0 if ui.local.catalog_ready()
                        && screen.contains("Claude · Auto")
                        && source.start_folder().is_some() =>
                    {
                        phase = 1;
                        cx.app().defer(move |_| {
                            ui.keymap.dispatch("model.list", None);
                        });
                    }
                    1 if screen.contains("Search models") && screen.contains("Opus") => {
                        phase = 2;
                        cx.app().defer(move |cx| {
                            type_text(cx.app(), "opus");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    2 if screen.contains("Select variant") => {
                        phase = 3;
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap()))
                        });
                    }
                    3 if !ui.dialogs.is_open() && screen.contains("Opus") => {
                        phase = 4;
                        let source = source.clone();
                        cx.app().defer(move |_| {
                            source.retry_home_catalog();
                            ui.keymap.dispatch("agent.cycle", None);
                            assert_eq!(ui.local.current().unwrap().model_id, "opus");
                            if folder {
                                let mut launch = opencode_tui::features::location::active(&ui);
                                launch.directory =
                                    agstui_opencode_transport::UNREPORTED_FOLDER.into();
                                opencode_tui::features::location::navigate_home(
                                    &ui,
                                    Some(source.record_home(launch)),
                                );
                                crate::shell_assembly::home_location(&ui, &source);
                            }
                        });
                    }
                    4 if screen.contains("Opus")
                        && opencode_tui::features::location::active(&ui).directory == "/demo" =>
                    {
                        // Finish the read triggered by the cycle before replacing
                        // the peer's reply. An invalidation joins a pending read.
                        let read = SwitchboardTransport::read_home_choices(
                            &ui.data,
                            &opencode_tui::features::location::active(&ui),
                        );
                        let flag = ready.clone();
                        ui.app.spawn(read, move |cx, ok| {
                            assert!(ok);
                            flag.set(true);
                            cx.app().request_redraw();
                        });
                        phase = 5;
                    }
                    5 if ready.get() => {
                        assert!(source.home_offers_agent("Claude · Auto").is_some());
                        let restore = remaining == 0;
                        calls.lock().unwrap().home.as_mut().unwrap().order = if restore {
                            Order::Explicit
                        } else {
                            Order::WithoutOpus
                        };
                        source.retry_home_catalog();
                        let read = SwitchboardTransport::read_home_choices(
                            &ui.data,
                            &opencode_tui::features::location::active(&ui),
                        );
                        let flag = ready.clone();
                        flag.set(false);
                        ui.app.spawn(read, move |cx, ok| {
                            assert!(ok);
                            flag.set(true);
                            cx.app().request_redraw();
                        });
                        phase = 6;
                    }
                    6 if ready.get() => {
                        let restored = remaining == 0;
                        assert_eq!(source.home_offers_agent("Claude · Code"), Some(restored));
                        assert_eq!(
                            ui.local.models(|rows| rows.iter().any(|m| m.id == "opus")),
                            restored
                        );
                        if restored {
                            assert!(screen.contains("Opus"), "{screen}");
                        } else {
                            assert!(screen.contains("Default"), "{screen}");
                            if remaining == count {
                                assert!(screen.contains("isn't offered"), "{screen}");
                            }
                            remaining -= 1;
                            if remaining > 0 || returns {
                                phase = 5;
                                cx.app().request_redraw();
                                return;
                            }
                        }
                        phase = 7;
                        cx.app().defer(move |cx| {
                            type_text(cx.app(), "go");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    7 if !returns && screen.contains("Opus isn't offered now") => {
                        assert!(
                            screen
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .contains("use Default."),
                            "{screen}"
                        );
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
                        assert_eq!(ui.textarea.borrow().as_ref().unwrap().text(), "go");
                        phase = 8;
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                        });
                    }
                    7 | 8 if screen.contains("Transcript ses_two") => {
                        assert_eq!(phase, if returns { 7 } else { 8 });
                        let calls = calls.lock().unwrap();
                        let peer = calls.home.as_ref().unwrap();
                        assert_eq!(peer.creates.len(), 1);
                        assert_eq!(peer.creates[0]["agentProgram"], "claude");
                        assert_eq!(
                            peer.creates[0]["model"],
                            if returns { json!("opus") } else { Value::Null }
                        );
                        assert_eq!(peer.creates[0]["workingDirectory"], "/demo");
                        assert_eq!(peer.prompts.len(), 1);
                        cx.quit();
                    }
                    _ => return,
                }
                cx.app().request_redraw();
            });
        },
    );
}

#[test]
fn slash_model_search_commits_the_named_effort_together() {
    shell_at(
        peer(Order::Explicit),
        Route::Home,
        |ui, source, calls, _| {
            let window = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let screen = frame.text();
                match phase {
                    0 if ui.dialogs.is_open() => cx.app().defer(move |_| ui.dialogs.clear()),
                    0 if ui.local.catalog_ready()
                        && screen.contains("Claude · Auto")
                        && source.start_folder().is_some() =>
                    {
                        phase = 1;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "/models");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    1 if screen.contains("Search models") && screen.contains("Opus") => {
                        phase = 2;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "opus high");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    2 if screen.contains("Select variant") => panic!("named effort was lost"),
                    2 if !ui.dialogs.is_open() && screen.contains("Opus") => {
                        assert_eq!(ui.local.variant().as_deref(), Some("high"));
                        phase = 3;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "go");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    3 if screen.contains("Transcript ses_two") => {
                        let calls = calls.lock().unwrap();
                        let peer = calls.home.as_ref().unwrap();
                        assert_eq!(peer.creates.len(), 1);
                        assert_eq!(peer.creates[0]["model"], "opus");
                        assert_eq!(peer.creates[0]["effort"], "high");
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    );
}

#[test]
fn autocomplete_prefix_enter_and_nonselected_tap_open_models() {
    for tap in [false, true] {
        shell_at(
            peer(Order::Explicit),
            Route::Home,
            move |ui, source, _, _| {
                let window = ui.weak();
                let mut phase = 0;
                let mut picker_seen = false;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = window.upgrade().unwrap();
                    let screen = frame.text();
                    assert!(
                        !screen.contains("No command or skill called /mo."),
                        "{screen}"
                    );
                    match phase {
                        0 if ui.dialogs.is_open() => {
                            picker_seen = true;
                            cx.app().defer(move |_| ui.dialogs.clear());
                        }
                        0 if picker_seen
                            && ui.local.catalog_ready()
                            && screen.contains("/demo")
                            && ui.textarea.borrow().as_ref().is_some_and(|area| {
                                ui.app.focused().is_some_and(|focus| focus.is(area))
                            })
                            && screen.contains("Claude · Auto")
                            && source.start_folder().is_some() =>
                        {
                            phase = 1;
                            cx.app().defer(move |cx| type_text(cx.app(), "/mo"));
                        }
                        1 if ui.keymap.mode() == "autocomplete" && screen.contains("/model") => {
                            phase = 2;
                            cx.app().defer(move |cx| {
                                cx.app().dispatch(Event::Key(
                                    KeyEvent::from_shortcut(if tap { "down" } else { "enter" })
                                        .unwrap(),
                                ))
                            });
                        }
                        2 if tap && ui.keymap.mode() == "autocomplete" => {
                            phase = 3;
                            cx.app()
                                .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "/model"));
                        }
                        2 | 3 if screen.contains("Search models") && screen.contains("Opus") => {
                            cx.quit()
                        }
                        _ => {}
                    }
                });
            },
        );
    }
}

#[test]
fn exact_model_alias_and_models_open_the_same_picker() {
    for word in ["/model", "/models"] {
        shell_at(
            peer(Order::Explicit),
            Route::Home,
            move |ui, source, _, _| {
                let window = ui.weak();
                let mut phase = 0;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = window.upgrade().unwrap();
                    let screen = frame.text();
                    match phase {
                        0 if ui.dialogs.is_open() => {
                            phase = 1;
                            cx.app().defer(move |_| ui.dialogs.clear());
                        }
                        1 if !ui.dialogs.is_open()
                            && ui.local.catalog_ready()
                            && source.start_folder().is_some()
                            && ui.textarea.borrow().as_ref().is_some_and(|area| {
                                ui.app.focused().is_some_and(|focus| focus.is(area))
                            }) =>
                        {
                            phase = 2;
                            cx.app().defer(move |cx| type_text(cx.app(), word));
                        }
                        2 if ui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|area| area.text() == word) =>
                        {
                            let slash = ui
                                .keymap
                                .commands()
                                .into_iter()
                                .find(|cmd| cmd.id == "model.list")
                                .unwrap()
                                .slash
                                .unwrap();
                            assert_eq!(slash.name, "models");
                            assert_eq!(
                                slash.aliases.iter().any(|alias| alias == "model"),
                                word == "/model"
                            );
                            phase = 3;
                            cx.app().defer(move |cx| {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                            });
                        }
                        3 if screen.contains("Search models") && screen.contains("Opus") => {
                            cx.quit()
                        }
                        _ => {}
                    }
                });
            },
        );
    }
}

#[test]
fn mode_alias_opens_agents_instead_of_models() {
    for word in ["/mode", "/agents"] {
        shell_at(
            peer(Order::Explicit),
            Route::Home,
            move |ui, source, _, _| {
                let window = ui.weak();
                let mut phase = 0;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = window.upgrade().unwrap();
                    let screen = frame.text();
                    assert!(!screen.contains("Search models"), "{screen}");
                    match phase {
                        0 if ui.dialogs.is_open() => {
                            phase = 1;
                            cx.app().defer(move |_| ui.dialogs.clear());
                        }
                        1 if !ui.dialogs.is_open()
                            && ui.local.catalog_ready()
                            && source.start_folder().is_some()
                            && screen.contains("/demo")
                            && screen.contains("Claude · Auto")
                            && ui.textarea.borrow().as_ref().is_some_and(|area| {
                                ui.app.focused().is_some_and(|focus| focus.is(area))
                            }) =>
                        {
                            assert!(crate::command_access::local_words(&ui).contains("mode"));
                            phase = 2;
                            cx.app().defer(move |cx| type_text(cx.app(), word));
                        }
                        2 if screen.contains(word)
                            && ui
                                .textarea
                                .borrow()
                                .as_ref()
                                .is_some_and(|area| area.text() == word) =>
                        {
                            phase = 3;
                            cx.app().defer(move |cx| {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                            });
                        }
                        3 if screen.contains("Search agents") => cx.quit(),
                        _ => {}
                    }
                });
            },
        );
    }
}
