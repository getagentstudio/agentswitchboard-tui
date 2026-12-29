use super::*;
#[test]
fn idle_frame_matches_the_same_opencode_session_with_plugin_disabled() {
    for width in [48, 120] {
        shell_width(
            TabCalls {
                no_approvals: true,
                ..Default::default()
            },
            Route::Session { id: FIRST.into() },
            width,
            |ui, _, _, _| {
                let owner = ui.weak();
                let mut before = None;
                ui.app.on_headless_frame(move |cx, frame| {
                    let ui = owner.upgrade().unwrap();
                    let text = frame.text();
                    if !text.contains("Transcript ses_one")
                        || !ui.local.catalog_ready()
                        || ui.textarea.borrow().is_none()
                    {
                        return;
                    }
                    if let Some(expected) = before.as_ref() {
                        assert_eq!(&text, expected);
                        cx.quit();
                        return;
                    }
                    for label in [
                        "Ready",
                        "Chats",
                        "Search",
                        "Reload live tail",
                        "The agent's own choice",
                    ] {
                        assert!(!text.contains(label), "{text}");
                    }
                    before = Some(text);
                    cx.app().defer(move |cx| {
                        let host: Rc<dyn opencode_plugin::Host> = ui.clone();
                        assert!(ui.plugins.set_active(
                            &host,
                            agstui_switchboard_plugin::PLUGIN_ID,
                            false
                        ));
                        cx.app().request_redraw();
                    });
                });
            },
        );
    }
}
