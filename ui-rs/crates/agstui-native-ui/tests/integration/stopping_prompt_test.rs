use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::input::{Event, KeyEvent};
use serde_json::{Value, json};
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

use super::watched_turn::Follow;
struct StoppingPeer {
    hold: bool,
    actions: Vec<Value>,
    proxy: opentui::app::AppProxy,
}
struct Submitted;
impl relay_server::Script for StoppingPeer {
    fn watch_opened(&mut self, id: u32, relay: &UnixStream) {
        assert!(
            self.proxy
                .send(Follow {
                    id,
                    relay: relay.try_clone().unwrap(),
                    sequence: 1
                })
                .is_ok()
        );
    }
    fn baseline(&self) -> Option<Value> {
        Some(json!({"kind":"turnBaseline","openTurnId":"active-turn"}))
    }
    fn take_hold(&mut self) -> bool {
        std::mem::take(&mut self.hold)
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_approvals_list" => Some(json!({"status":"ready","items":[]})),
            "session_command_interrupt" | "session_command_submit" => {
                self.actions.push(args["request"]["action"].clone());
                self.hold = true;
                if name == "session_command_submit" {
                    assert!(self.proxy.send(Submitted).is_ok());
                }
                Some(
                    json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"cannotTellYet"}}),
                )
            }
            _ => None,
        }
    }
}
#[test]
fn enter_while_stopping_reaches_the_relay_once() {
    exercise(false, false);
}
#[test]
fn second_escape_leaves_only_the_live_stopping_status() {
    exercise(true, false);
}
#[test]
fn escape_during_stop_keeps_editor_and_cancels_replay() {
    exercise(false, true);
}
fn exercise(escape: bool, cancel: bool) {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let mut peer = StoppingPeer {
        hold: false,
        actions: vec![],
        proxy: app.proxy(),
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer.actions
    });
    let stream = std::rc::Rc::new(std::cell::RefCell::new(None));
    let opened = stream.clone();
    app.on_message(move |_, f: &Follow| {
        opened.replace(Some(Follow {
            id: f.id,
            relay: f.relay.try_clone().unwrap(),
            sequence: 1,
        }));
    });
    app.on_message(|cx, _: &Submitted| cx.quit());
    app.set_timeout(Duration::from_secs(5), |cx| {
        eprintln!("{}", cx.app().capture().unwrap().text());
        cx.quit();
    });
    let kept = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = kept.clone();
    run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
            session: Some(SESSION.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |ui| {
            let weak = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let screen = frame.text();
                match phase {
                    0 if screen.contains("Interrupt turn")
                        && screen.contains("Native transcript") =>
                    {
                        phase = 1;
                        cx.app().defer(move |cx| {
                            if escape {
                                for _ in 0..2 {
                                    cx.app().dispatch(Event::Key(
                                        KeyEvent::from_shortcut("escape").unwrap(),
                                    ));
                                }
                            } else {
                                crate::shell_schedule::tap_word(cx.app(), "Interrupt turn")
                            }
                        });
                    }
                    1 if screen.contains("stopping…") => {
                        assert!(
                            !weak
                                .upgrade()
                                .unwrap()
                                .toasts
                                .current()
                                .is_some_and(|t| t.message == "stopping…")
                        );
                        phase = 2;
                        eprintln!("Enter during stopping…");
                        cx.app().defer(|cx| {
                            for key in ["g", "o", "enter"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    2 if screen.contains("Waiting for the stop") => {
                        assert!(screen.contains("Esc keeps the text"));
                        phase = 3;
                        if cancel {
                            cx.app().defer(|cx| cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap())));
                        } else {
                            stream.borrow_mut().as_mut().unwrap().send(json!({"kind":"turnActivity","activity":"ended","turnId":"active-turn"}));
                        }
                    }
                    3 if cancel && !screen.contains("Waiting for the stop") => {
                        assert_eq!(weak.upgrade().unwrap().textarea.borrow().as_ref().unwrap().text(), "go");
                        phase = 4;
                        stream.borrow_mut().as_mut().unwrap().send(json!({"kind":"turnActivity","activity":"ended","turnId":"active-turn"}));
                    }
                    4 if !screen.contains("stopping…") => {
                        observed.set(true);
                        assert_eq!(weak.upgrade().unwrap().textarea.borrow().as_ref().unwrap().text(), "go");
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    )
    .unwrap();
    let actions = server.join().unwrap();
    if cancel {
        assert!(kept.get());
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0]["targetTurnId"], "active-turn");
        return;
    }
    assert_eq!(actions.len(), 2, "{actions:?}");
    assert_eq!(actions[0]["targetTurnId"], "active-turn");
    assert_eq!(actions[1]["kind"], "autoPrompt");
    assert_eq!(actions[1]["parts"][0]["text"], "go");
}
