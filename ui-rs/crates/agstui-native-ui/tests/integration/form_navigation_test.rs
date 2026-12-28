use super::relay_server;
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::input::{Event, KeyEvent};
use relay_server::WORKSPACE;
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};
#[test]
fn the_navigation_commands_work_while_an_inline_form_owns_input() {
    use adapter_api::generated::V2Event;
    use opencode_tui::routes::session::form::{FORM_MODE, FormPrompt};
    use opentui::widget::Container;
    use relay_server::SESSION;

    crate::shell_schedule::one_worker!();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || relay_server::serve(relay, Arc::default(), false));
    let options = CliOptions {
        machine: None,
        session: Some(SESSION.parse().unwrap()),
        workspace: Some(WORKSPACE.parse().unwrap()),
    };
    let result = run_with_stream(
        crate::shell_schedule::default_app(),
        ui,
        options,
        Arc::new(ManualLinkClock::new()),
        None,
        |tui| {
            // Hold the question-first ordering until every key has been routed.
            let question: V2Event = serde_json::from_value(serde_json::json!({
                    "id":"evt_question", "created":1, "type":"form.created",
                    "location":{"directory":agstui_opencode_transport::UNREPORTED_FOLDER},
                    "data":{"form":{"id":"frm_question","sessionID":SESSION,
                        "title":"Which notebook?","fields":[{"key":"name","type":"string","title":"Name"}]}}
                })).unwrap();
            tui.data.apply([question]);
            let form = tui.data.read(|state| state.forms(SESSION, None)[0].clone());
            let prompt = FormPrompt::new(tui, form);
            tui.app.root().add(prompt.root());
            let weak = tui.weak();
            let mut phase = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let _mounted = &prompt;
                let ui = weak.upgrade().unwrap();
                let commands = ["sessions", "sessions", "search", "approvals"];
                if phase == 8 {
                    phase += 1;
                    cx.app().defer(|cx| {
                        for _ in 0..2 {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("ctrl+c").unwrap()));
                        }
                    });
                    return;
                }
                let Some(name) = commands.get(phase / 2).copied() else {
                    return;
                };
                if phase % 2 == 1 {
                    let Some(key) = ui.dialogs.key() else { return };
                    assert_eq!(key, format!("switchboard.agstui/switchboard.{name}"));
                    cx.app().defer(move |_| ui.dialogs.clear());
                } else {
                    if !frame.text().contains("Chats") || ui.dialogs.is_open() {
                        return;
                    }
                    assert_eq!(ui.keymap.mode(), FORM_MODE);
                    let step = phase;
                    cx.app().defer(move |cx| match step {
                        0 => crate::shell_schedule::tap_word(cx.app(), "Chats"),
                        2 => {
                            for key in ["ctrl+x", "l"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        }
                        _ => {
                            ui.keymap.dispatch(&format!("switchboard.{name}"), None);
                        }
                    });
                }
                phase += 1;
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |_| {
                panic!("empty inline form swallowed both exit keys")
            });
        },
    );
    assert_eq!(result, Ok(()));
    server.join().unwrap();
}
