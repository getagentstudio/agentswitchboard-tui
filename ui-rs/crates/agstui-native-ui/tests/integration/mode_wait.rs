//! Native input, the real submit chain and a peer that never returns the settings response.
use super::{
    relay_server::{self, Script},
    selection_relay::{Choice, Peer},
};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::{App, AppProxy},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq)]
enum Ending {
    Escape,
    StopRetry,
    Same,
    Changed,
    Unnamed,
    Unlisted,
    Locked,
    Failed,
    Pick,
}
struct Asked;
struct SilentMode {
    proxy: AppProxy,
    peer: Peer,
    hold: bool,
    ending: Ending,
}
impl Script for SilentMode {
    fn take_hold(&mut self) -> bool {
        std::mem::take(&mut self.hold)
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        if name == "session_settings_change" {
            if self.ending == Ending::Pick && self.peer.settings == 1 {
                assert_eq!(args["mode"], "plan");
                self.peer.settings += 1;
                return Some(
                    json!({"current":{"model":"sonnet-id","mode":"plan","effort":"high"},"applied":{"mode":"plan"}}),
                );
            }
            self.hold = true;
            assert!(self.proxy.send(Asked).is_ok());
        }
        if name == "session_command_submit" {
            assert!(
                !matches!(self.ending, Ending::Escape | Ending::StopRetry),
                "Escape sent the prompt"
            );
            assert_eq!(args["request"]["action"]["settings"], json!({}));
        }
        let mut response = self.peer.reply(name, args)?;
        if name == "session_capabilities" {
            if self.peer.settings > 0 && self.ending == Ending::Changed {
                response["current"]["mode"] = json!("plan");
            }
            if self.peer.settings > 0 {
                match self.ending {
                    Ending::Failed => return Some(json!({"kind":"refused"})),
                    Ending::Locked => {
                        response["current"]["mode"] = Value::Null;
                        response["can"]["changeSettings"] = json!({"no":"agentCannot"});
                    }
                    Ending::Pick if self.peer.settings == 2 => {
                        response["current"]["mode"] = json!("plan")
                    }
                    Ending::Pick | Ending::Unnamed => response["current"]["mode"] = Value::Null,
                    Ending::Unlisted => response["current"]["mode"] = json!("other"),
                    _ => {}
                }
            }
            let Some(modes) = response["modes"].as_array_mut() else {
                panic!("the test peer lost its modes")
            };
            modes.insert(
                1,
                json!({"id":"bypassPermissions","name":"Bypass Permissions"}),
            );
        }
        Some(response)
    }
}
fn exercise(ending: Ending) {
    let escape = ending == Ending::Escape;
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let sent = relay_server::prompt_count(&app);
    let clock = Arc::new(ManualLinkClock::new());
    let timer = clock.clone();
    app.on_message(move |cx, _: &Asked| {
        timer.advance(Duration::from_secs(2));
        cx.app().request_redraw();
    });
    let proxy = app.proxy();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut state = SilentMode {
            peer: Peer::new(Choice::Mode, proxy.clone()),
            proxy,
            hold: false,
            ending,
        };
        relay_server::serve_ordered(relay, Arc::default(), false, None, Some(&mut state), None);
        (state.peer.settings, state.peer.prompts)
    });
    let done = Rc::new(Cell::new(false));
    let observed = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(relay_server::WORKSPACE.parse().unwrap()),
        },
        clock.clone(),
        None,
        |tui| {
            let mut phase = 0;
            let progress = Rc::new(Cell::new(phase));
            let record = progress.clone();
            let weak = tui.weak();
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") => &["enter"],
                    // Advancing the settings clock must not expire the independent startup approval read.
                    1 if screen.contains("Claude · Code")
                        && screen.contains("Sonnet 4")
                        && agstui_switchboard_plugin::PluginHandle::for_window()
                            .and_then(|handle| handle.picker_snapshot().active)
                            .and_then(|chat| chat.approvals)
                            .is_some_and(|slot| slot.fresh_items().is_some()) =>
                    {
                        assert!(
                            ui.local
                                .agents()
                                .iter()
                                .any(|a| a.id.as_str().contains("needs owner approval"))
                        );
                        &["shift+tab"]
                    }
                    2 if screen.contains("Claude · Plan") => &["g", "o", "enter"],
                    3 if screen.contains("Waiting for the mode change") => {
                        assert!(screen.contains("Esc to stop waiting"));
                        assert_eq!(sent.get(), 0);
                        if escape {
                            &["escape"]
                        } else {
                            clock.advance(Duration::from_secs(13));
                            &[]
                        }
                    }
                    4 if escape
                        && !screen.contains("Waiting for the mode change")
                        && ui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|a| a.text() == "go") =>
                    {
                        assert_eq!(sent.get(), 0);
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    4 if !escape
                        && screen.contains("Mode not confirmed")
                        && screen.contains("Claude · Code")
                        && ui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|a| a.text() == "go") =>
                    {
                        &["enter"]
                    }
                    5 if screen.contains("Esc to stop waiting") => {
                        assert_eq!(sent.get(), 0);
                        if ending == Ending::StopRetry {
                            &["escape"]
                        } else {
                            clock.advance(Duration::from_secs(50));
                            &[]
                        }
                    }
                    6 if ending == Ending::Failed && !screen.contains("Couldn't read the mode") => {
                        clock.advance(Duration::from_secs(1));
                        cx.app().request_redraw();
                        return;
                    }
                    6 if ending == Ending::Changed
                        && screen.contains("Claude · Plan")
                        && screen.contains("The mode is now Plan. Press Enter to send.")
                        && ui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|a| a.text() == "go") =>
                    {
                        assert_eq!(sent.get(), 0);
                        &["enter"]
                    }
                    6 if (screen.contains("The agent doesn't name its mode")
                        || screen.contains("Couldn't read the mode"))
                        && screen.contains("Press Enter to") =>
                    {
                        assert_eq!(sent.get(), 0);
                        if ending == Ending::Pick {
                            &["shift+tab"]
                        } else {
                            // A stale host draft forces OpenCode to commit /agent before /model.
                            // No picker or cycle command ran after recovery.
                            ui.local.set_agent("Claude · Plan");
                            assert_eq!(ui.local.agent().unwrap().id.as_str(), "Claude · Plan");
                            &["enter"]
                        }
                    }
                    7 if ending == Ending::Pick && screen.contains("Claude · Code") => {
                        &["shift+tab"]
                    }
                    8 if ending == Ending::Pick && screen.contains("Claude · Plan") => &["enter"],
                    6 | 7 | 9 if sent.get() == 1 => {
                        assert!(if ending == Ending::Changed {
                            phase == 7 && screen.contains("Claude · Plan")
                        } else if ending == Ending::Pick {
                            phase == 9
                        } else if matches!(
                            ending,
                            Ending::Unnamed | Ending::Unlisted | Ending::Locked | Ending::Failed
                        ) {
                            phase == 7 && !screen.contains("Press Enter to send")
                        } else {
                            ending == Ending::Same && screen.contains("Claude · Code")
                        });
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    6 if ending == Ending::StopRetry
                        && !screen.contains("Esc to stop waiting")
                        && ui
                            .textarea
                            .borrow()
                            .as_ref()
                            .is_some_and(|a| a.text() == "go") =>
                    {
                        observed.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                phase += 1;
                record.set(phase);
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), move |cx| {
                eprintln!(
                    "phase {}\n{}",
                    progress.get(),
                    cx.app().capture().unwrap().text()
                );
                cx.quit()
            });
        },
    );
    assert_eq!(result, Ok(()));
    let counts = server.join().unwrap();
    assert_eq!(
        counts,
        (
            if ending == Ending::Pick { 2 } else { 1 },
            usize::from(!matches!(ending, Ending::StopRetry | Ending::Escape))
        )
    );
    assert!(done.get());
}
#[test]
fn unknown_retry_sends_once() {
    exercise(Ending::Unnamed);
    exercise(Ending::Unlisted);
}
#[test]
fn unknown_after_failed_reads() {
    exercise(Ending::Failed);
}
#[test]
fn unknown_locked() {
    exercise(Ending::Locked);
}
#[test]
fn unknown_pick() {
    exercise(Ending::Pick);
}
#[test]
fn escape_keeps_the_prompt_unsent() {
    exercise(Ending::Escape);
}
#[test]
fn timeout_keeps_retry_waiting_until_escape() {
    exercise(Ending::StopRetry);
}

#[test]
fn late_mode_needs_a_new_enter_under_the_new_foot() {
    exercise(Ending::Changed);
}
#[test]
fn confirmed_same_mode_releases_exactly_one_waiting_prompt() {
    exercise(Ending::Same);
}
