use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::input::{Event, KeyEvent};
use serde_json::{Value, json};
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

use super::watched_turn::Follow;
struct StoppingPeer {
    hold: bool,
    refusal: bool,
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
                if name == "session_command_interrupt" {
                    let outcome = if self.refusal {
                        json!({"kind":"refused","reason":"badRequest"})
                    } else {
                        json!({"kind":"onRecord","receipt":1})
                    };
                    return Some(
                        json!({"commandId":args["request"]["requestId"],"outcome":outcome,"routerReply":{"ending":{"kind":"stopRequested"}}}),
                    );
                }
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
    exercise(false, false, Action::Normal);
}
#[test]
fn second_escape_leaves_only_the_live_stopping_status() {
    exercise(true, false, Action::Normal);
}
#[test]
fn escape_during_stop_keeps_editor_and_cancels_replay() {
    exercise(false, true, Action::Normal);
}
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Normal,
    Refuse,
    Edit,
    Dialog,
    Timeout,
    Leave,
}
#[test]
fn refused_stop_never_replays() {
    exercise(false, false, Action::Refuse);
}
#[test]
fn edited_stop_wait_explains_cancellation() {
    exercise(false, false, Action::Edit);
}
#[test]
fn dialog_ends_stop_wait() {
    exercise(false, false, Action::Dialog);
}
#[test]
fn unanswered_stop_does_not_send_after_deadline() {
    exercise(false, false, Action::Timeout);
}
#[test]
fn leaving_the_chat_ends_the_stop_wait() {
    exercise(false, false, Action::Leave);
}
fn exercise(escape: bool, cancel: bool, action: Action) {
    use super::list_order::{ListGate, Order};
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let mut peer = StoppingPeer {
        hold: false,
        refusal: action == Action::Refuse,
        actions: vec![],
        proxy: app.proxy(),
    };
    let gate = ListGate::new(&app, Order::ListsFirst, false, None);
    gate.allow_reply();
    gate.hold_next("session_command_interrupt");
    let peer_gate = gate.clone();
    let server = std::thread::spawn(move || {
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut peer),
            Some(peer_gate),
        );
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
    let clock = Arc::new(ManualLinkClock::new());
    run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
            session: Some(SESSION.parse().unwrap()),
        },
        clock.clone(),
        None,
        |ui| {
            let weak = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let screen = frame.text();
                match phase {
                    0 if screen.contains("esc interrupt")
                        && screen.contains("Native transcript") =>
                    {
                        phase = 1;
                        let ui=weak.upgrade().unwrap();
                        cx.app().defer(move |cx| {
                            if escape {
                                for _ in 0..2 {
                                    cx.app().dispatch(Event::Key(
                                        KeyEvent::from_shortcut("escape").unwrap(),
                                    ));
                                }
                            } else {
                                assert_eq!(ui.keymap.dispatch("switchboard.interrupt.tap",None),opentui::keymap::RunResult::Ok);
                            }
                        });
                    }
                    1 if gate.arrived() => {
                        assert!(
                            !weak
                                .upgrade()
                                .unwrap()
                                .toasts
                                .current()
                                .is_some_and(|t| t.message == "Stopping…")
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
                    2 if gate.arrived() && screen.contains("Waiting for the stop") => {
                        assert!(screen.contains("Esc keeps the text"));
                        phase = 3;
                        if action==Action::Timeout {clock.advance(agstui_driving_core::COMMAND_CALL_BUDGET);}
                        else if action==Action::Leave {
                            let ui=weak.upgrade().unwrap();
                            cx.app().defer(move |_|ui.navigate(opencode_tui::Route::Home));
                            phase=7;
                        }
                        else if action==Action::Refuse {gate.release();}
                        else if matches!(action,Action::Edit|Action::Dialog){
                            let key=if action==Action::Edit{"x"}else{"ctrl+p"};
                            cx.app().defer(move |cx|cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap())));
                        } else if cancel {
                            cx.app().defer(|cx| cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap())));
                        } else {
                            gate.release();
                            phase=5;
                        }
                    }
                    5 if screen.contains("Waiting for the stop") && !screen.contains("Stopping…")=>{
                            phase=6;
                            stream.borrow_mut().as_mut().unwrap().send(json!({"kind":"turnActivity","activity":"ended","turnId":"active-turn"}));
                    }
                    7 if matches!(*weak.upgrade().unwrap().route(),opencode_tui::Route::Home)=>{
                        let ui=weak.upgrade().unwrap();
                        phase=3;
                        cx.app().defer(move |_|ui.navigate(opencode_tui::Route::Session{id:SESSION.into()}));
                    }
                    3 if action==Action::Dialog && weak.upgrade().unwrap().dialogs.is_open()=>{
                        cx.app().defer(|cx|cx.app().dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap())));
                    }
                    3 if !screen.contains("Waiting for the stop") && (cancel || screen.contains(match action{
                       Action::Refuse=>"the stop failed", Action::Edit=>"the text changed", Action::Dialog|Action::Leave=>"the wait ended", Action::Timeout=>"the stop was not confirmed", Action::Normal=>return
                    })) => {
                        if action!=Action::Refuse{gate.release();}
                        assert_eq!(weak.upgrade().unwrap().textarea.borrow().as_ref().unwrap().text(), if action==Action::Edit{"gox"}else{"go"});
                        phase = 4;
                        stream.borrow_mut().as_mut().unwrap().send(json!({"kind":"turnActivity","activity":"ended","turnId":"active-turn"}));
                    }
                    4 if !screen.contains("Stopping…") => {
                        observed.set(true);
                        assert_eq!(weak.upgrade().unwrap().textarea.borrow().as_ref().unwrap().text(), if action==Action::Edit{"gox"}else{"go"});
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    )
    .unwrap();
    let actions = server.join().unwrap();
    if cancel || action != Action::Normal {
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
