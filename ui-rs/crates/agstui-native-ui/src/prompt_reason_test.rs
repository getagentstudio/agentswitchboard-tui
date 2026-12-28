use super::*;
#[test]
fn bypass_refusal_tracks_home_draft() {
    for width in [120, 38] {
        super::super::super::dialog_input::shell_width(
            peer(Order::Explicit),
            Route::Home,
            width,
            |ui, source, calls, clock| {
                let weak = ui.weak();
                let mut step = 0;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = weak.upgrade().unwrap();
                    let screen = frame.text().split_whitespace().collect::<String>();
                    let reason = screen.contains("BypassneedsanapprovalinSwitchboard.");
                    let key = match step {
                        0 if ui.dialogs.is_open() => {
                            cx.app().defer(move |_| ui.dialogs.clear());
                            return;
                        }
                        0 if ui.local.catalog_ready() && source.start_folder().is_some() => {
                            let Some(agent) = ui
                                .local
                                .agents()
                                .into_iter()
                                .find(|a| a.id.as_str().contains("Bypass"))
                            else {
                                return;
                            };
                            let id = agent.id.to_string();
                            step = 1;
                            cx.app().defer(move |cx| {
                                ui.local.set_agent(&id);
                                type_text(cx.app(), "draft");
                                cx.app().dispatch(Event::Key(
                                    KeyEvent::from_shortcut("enter").unwrap(),
                                ));
                            });
                            return;
                        }
                        1 if ui
                            .toasts
                            .current()
                            .is_some_and(|t| t.message.contains("Bypass needs")) =>
                        {
                            step = 2;
                            clock.advance(std::time::Duration::from_secs(20));
                            cx.app().defer(move |_| ui.toasts.dismiss());
                            return;
                        }
                        2 if ui.toasts.current().is_none()
                            && editor_state(&ui).is_some_and(|(t, _)| t == "draft") =>
                        {
                            assert!(reason, "{}", frame.text());
                            "x"
                        }
                        3 if screen.contains("draftx") => {
                            assert!(!reason);
                            "backspace"
                        }
                        4 if !screen.contains("draftx") => {
                            step = 5;
                            cx.app().defer(move |_| ui.local.set_agent("Claude · Plan"));
                            return;
                        }
                        5 if ui
                            .local
                            .agent()
                            .is_some_and(|a| a.id.as_str() == "Claude · Plan")
                            && !reason =>
                        {
                            "enter"
                        }
                        6 if calls.lock().unwrap().home.as_ref().unwrap().prompts.len() == 1 => {
                            assert_eq!(
                                calls.lock().unwrap().home.as_ref().unwrap().creates.len(),
                                1
                            );
                            cx.quit();
                            return;
                        }
                        _ => return,
                    };
                    step += 1;
                    cx.app().defer(move |cx| {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
                    });
                });
            },
        );
    }
}
