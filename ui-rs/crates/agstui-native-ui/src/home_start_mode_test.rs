use super::super::super::dialog_input::{shell_at, type_text};
use super::super::home_enter::peer;
use super::*;

#[test]
fn refused_plan_returns_to_auto_with_the_draft() {
    shell_at(peer(Order::Decline), Route::Home, |ui, source, calls, _| {
        let window = ui.weak();
        let mut sent = false;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = window.upgrade().unwrap();
            if !sent && ui.dialogs.is_open() {
                cx.app().defer(move |_| ui.dialogs.clear());
            } else if !sent && ui.local.catalog_ready() && source.start_folder().is_some() {
                sent = true;
                cx.app().defer(move |cx| {
                    ui.local.set_agent("Claude · Plan");
                    type_text(cx.app(), "go");
                    cx.app()
                        .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                });
            } else if sent
                && matches!(*ui.route(), Route::Home)
                && frame.text().contains("Only an owner")
                && frame
                    .text()
                    .lines()
                    .any(|line| line.trim().trim_start_matches('┃').trim() == "go")
                && editor_state(&ui).is_some_and(|(text, _)| text == "go")
            {
                assert_eq!(
                    calls.lock().unwrap().home.as_ref().unwrap().creates[0]["mode"],
                    "plan"
                );
                assert!(frame.text().contains("Claude · Auto"), "{}", frame.text());
                cx.quit();
            }
        });
    });
}

#[test]
fn auto_first_for_each_program_and_in_create() {
    shell_at(
        peer(Order::CarryAgent),
        Route::Home,
        |ui, source, calls, _| {
            let window = ui.weak();
            let mut submitted = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                if !submitted && ui.dialogs.is_open() {
                    cx.app().defer(move |_| ui.dialogs.clear());
                } else if !submitted && ui.local.catalog_ready() && source.start_folder().is_some()
                {
                    assert_eq!(
                        ui.local
                            .agents()
                            .into_iter()
                            .map(|a| a.id.0)
                            .collect::<Vec<_>>(),
                        [
                            "Claude · Auto",
                            "Claude · Code",
                            "Claude · Plan",
                            "Antigravity · Auto",
                            "Antigravity · Plan"
                        ]
                    );
                    assert!(frame.text().contains("Claude · Auto"));
                    submitted = true;
                    cx.app().defer(move |cx| {
                        for expected in ["Claude · Code", "Claude · Plan", "Antigravity · Auto"]
                        {
                            cx.app().dispatch(Event::Key(
                                KeyEvent::from_shortcut("shift+tab").unwrap(),
                            ));
                            assert_eq!(ui.local.agent().unwrap().id.as_str(), expected);
                        }
                        type_text(cx.app(), "go");
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                    });
                } else if submitted
                    && !calls
                        .lock()
                        .unwrap()
                        .home
                        .as_ref()
                        .unwrap()
                        .creates
                        .is_empty()
                {
                    let calls = calls.lock().unwrap();
                    let request = &calls.home.as_ref().unwrap().creates[0];
                    assert_eq!(request["agentProgram"], "antigravity");
                    assert_eq!(request["mode"], "auto");
                    cx.quit();
                }
            });
        },
    );
}

#[test]
fn plan_is_for_one_chat_and_survives_reopen() {
    shell_at(
        peer(Order::CarryAgent),
        Route::Home,
        |ui, source, calls, _| {
            let window = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = window.upgrade().unwrap();
                let home = matches!(*ui.route(), Route::Home);
                let screen = frame.text();
                match phase {
                    0 if ui.dialogs.is_open() => {
                        cx.app().defer(move |_| ui.dialogs.clear());
                        return;
                    }
                    0 if ui.local.catalog_ready() && source.start_folder().is_some() => {
                        cx.app().defer(move |cx| {
                            ui.local.set_agent("Claude · Plan");
                            type_text(cx.app(), "go");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    1 | 3
                        if !home
                            && screen.contains("Transcript ses_two")
                            && screen.contains("Claude · Plan") =>
                    {
                        assert_eq!(
                            calls.lock().unwrap().home.as_ref().unwrap().creates[0]["mode"],
                            "plan"
                        );
                        if phase == 3 {
                            cx.quit();
                            return;
                        }
                        cx.app().defer(move |cx| {
                            type_text(cx.app(), "/new");
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                        });
                    }
                    2 if home
                        && source.home_offers_agent("Claude · Plan") == Some(true)
                        && screen.contains("Claude · Auto") =>
                    {
                        cx.app().defer(move |_| ui.show_session(SECOND.into()));
                    }
                    _ => return,
                }
                phase += 1;
            });
        },
    );
}
