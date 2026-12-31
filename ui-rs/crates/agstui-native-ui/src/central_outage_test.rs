//! The directory and approvals use Central. Pages, follows and sends use the local link.
use super::{
    FIRST, Route, SECOND, TabCalls,
    dialog_input::{shell, type_text},
    tab_json,
};
use serde_json::{Value, json};
use std::{cell::Cell, rc::Rc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    Refused,
    Empty,
    Late,
    Focus,
}

#[derive(Debug)]
pub(super) struct Peer {
    fault: Fault,
    running: bool,
    away: bool,
    lists: usize,
    faults: usize,
    unavailable: usize,
    pub(super) hold_list: bool,
}

impl Peer {
    pub(super) fn reply(&mut self, name: &str, rpc: &Value) -> Option<String> {
        match name {
            "session_list" => {
                self.lists += 1;
                if self.lists == 1 || !self.away {
                    return None;
                }
                self.faults += 1;
                match self.fault {
                    Fault::Refused => {
                        return Some(
                            "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n".into(),
                        );
                    }
                    Fault::Empty => {
                        return Some(tab_json(
                            rpc,
                            json!({"sessions":[],"machines":[],"partial":false}),
                        ));
                    }
                    Fault::Late => self.hold_list = true,
                    Fault::Focus => return None,
                }
            }
            "session_focus" if self.away && self.fault == Fault::Focus => {
                self.faults += 1;
                assert_eq!(rpc["params"]["arguments"]["target"]["sessionId"], SECOND);
                return Some(tab_json(
                    rpc,
                    json!({"accepted":false,"currentSwitchNumber":rpc["params"]["arguments"]["switchNumber"]}),
                ));
            }
            "session_approvals_list" if self.away => {
                self.unavailable += 1;
                return Some(tab_json(
                    rpc,
                    json!({"status":"unavailable","reason":"Central unavailable"}),
                ));
            }
            "session_approvals_list" if self.unavailable > 0 => {
                return Some(tab_json(
                    rpc,
                    json!({"status":"ready","items":[
                        {"kind":"providerApproval","requestId":"recover","title":"Read after Central returns",
                        "options":[{"id":1,"effect":"allow","lasts":"thisRequest","allowAlways":false,"label":"Allow once"}]}
                    ]}),
                ));
            }
            "events_observe" if self.running => {
                let item = json!({"phase":"history","cursor":{"epoch":"9","sequence":"1"},"record":{"sequence":1,"event":{"kind":"turnBaseline","openTurnId":"live"}}});
                let events = format!(
                    "event: item\ndata: {item}\n\nevent: snapshotEnd\ndata: {{\"cursor\":{{\"epoch\":\"9\",\"sequence\":\"1\"}}}}\n\n"
                );
                return Some(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{events}\r\n",
                    events.len()
                ));
            }
            _ => {}
        }
        None
    }
}

fn exercise(fault: Fault, running: bool, drafting: bool) {
    let calls = TabCalls {
        no_approvals: true,
        outage: Some(Peer {
            fault,
            running,
            away: false,
            lists: 0,
            faults: 0,
            unavailable: 0,
            hold_list: false,
        }),
        ..Default::default()
    };
    shell(calls, move |ui, source, history, clock| {
        let weak = ui.weak();
        let mut phase = 0;
        let finished = Rc::new(Cell::new(false));
        let mut elapsed = 0;
        let mut recovery_seconds = 0;
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = weak.upgrade().unwrap();
            let text = frame.text();
            let editor = || ui.textarea.borrow().as_ref().map(|area| area.text());
            if phase > 0 {
                assert!(
                    matches!(&*ui.route(),Route::Session{id} if id.as_str()==FIRST),
                    "{fault:?} phase {phase}: {text}"
                );
                assert!(
                    ui.tabs.open_ids(&ui).iter().any(|id| id == FIRST),
                    "{fault:?}: {text}"
                );
            }
            // Advance between calls. A jump during the scripted reply would
            // expire its five-second budget and test a different outage.
            let advance_between_reads = |seconds| {
                source.read_chat(|core, _, _, _, _, target| {
                    let slot = core.approvals(target.unwrap()).unwrap();
                    if slot.is_refreshing() {
                        return false;
                    }
                    clock.advance(Duration::from_secs(seconds));
                    true
                })
            };
            match phase {
                0 if text.contains("Transcript ses_one")
                    && (text.contains("esc interrupt") == running)
                    && ui.local.catalog_ready()
                    && !history.lock().unwrap().observations.is_empty() =>
                {
                    phase = 1;
                    cx.app().defer(move |cx| type_text(cx.app(), "local"));
                }
                1 if editor().as_deref() == Some("local") => {
                    phase = 2;
                    history.lock().unwrap().outage.as_mut().unwrap().away = true;
                    let client = source.clone();
                    let done = finished.clone();
                    cx.app().spawn(
                        async move {
                            if fault == Fault::Focus {
                                assert!(!client.open_session(SECOND).await);
                            } else {
                                let ok = client.refresh_sessions().await;
                                assert_eq!(ok, fault != Fault::Refused);
                            }
                        },
                        move |cx, ()| {
                            done.set(true);
                            cx.app().request_redraw();
                        },
                    );
                    cx.app().request_redraw();
                }
                2 if finished.get()
                    || fault == Fault::Late
                        && history.lock().unwrap().outage.as_ref().unwrap().faults > 0 =>
                {
                    assert_eq!(editor().as_deref(), Some("local"));
                    assert!(
                        source.prompt_loss_reason(Some(FIRST)).is_none(),
                        "{fault:?} blocked the local prompt"
                    );
                    assert!(
                        source.focused_info(FIRST).is_some(),
                        "{fault:?} hid focused metadata"
                    );
                    assert!(text.contains("Transcript ses_one"));
                    if running {
                        assert!(text.contains("esc interrupt"), "{text}");
                    }
                    phase = 3;
                    cx.app().defer(move |cx| {
                        if drafting {
                            type_text(cx.app(), " text");
                        }
                        ui.keymap.dispatch("prompt.submit", None);
                    });
                }
                3 if text.contains("Answer after reopen") && finished.get() => {
                    let calls = history.lock().unwrap();
                    assert_eq!(calls.action_targets, [FIRST]);
                    assert_eq!(
                        calls.actions[0]["parts"][0]["text"],
                        if drafting { "local text" } else { "local" }
                    );
                    assert!(calls.outage.as_ref().unwrap().faults > 0);
                    drop(calls);
                    phase = 4;
                    let client = source.clone();
                    cx.app().spawn(
                        async move {
                            client.refresh_approvals().await;
                        },
                        move |_, ()| {
                            ui.keymap.dispatch("switchboard.approvals", None);
                        },
                    );
                }
                4 if text.contains("Central unavailable") => {
                    phase = 5;
                    assert!(history.lock().unwrap().outage.as_ref().unwrap().unavailable > 0);
                    cx.app().request_redraw();
                }
                5 if elapsed < 300 => {
                    assert!(ui.dialogs.is_open(), "lost requests at {elapsed}s");
                    if advance_between_reads(30) {
                        elapsed += 30;
                    }
                    cx.app().request_redraw();
                }
                5 if history.lock().unwrap().outage.as_ref().unwrap().unavailable >= 2 => {
                    assert!(
                        text.contains("Central unavailable")
                            || text.contains("Refreshing approvals"),
                        "{text}"
                    );
                    assert!(
                        text.contains("Can't read approvals since") && text.contains("/approvals"),
                        "{text}"
                    );
                    history.lock().unwrap().outage.as_mut().unwrap().away = false;
                    let retry = source.clone();
                    cx.app().spawn(
                        async move {
                            retry.refresh_approvals().await;
                        },
                        |_, ()| {},
                    );
                    phase = 6;
                    cx.app().request_redraw();
                }
                6 if text.contains("Read after Central returns") => {
                    assert!(!text.contains("Central unavailable"));
                    assert_eq!(elapsed, 300);
                    assert_eq!(history.lock().unwrap().action_targets, [FIRST]);
                    assert_eq!(history.lock().unwrap().observations, [FIRST]);
                    cx.quit();
                }
                6 if recovery_seconds < 60 => {
                    if advance_between_reads(1) {
                        recovery_seconds += 1;
                    }
                    cx.app().request_redraw();
                }
                2 | 5 => cx.app().request_redraw(),
                _ => {}
            }
        });
    });
}
#[test]
fn refused_directory_keeps_a_local_chat() {
    exercise(Fault::Refused, false, false);
}
#[test]
fn empty_directory_keeps_a_local_chat() {
    exercise(Fault::Empty, false, false);
}
#[test]
fn late_directory_keeps_a_local_chat() {
    exercise(Fault::Late, false, false);
}
#[test]
fn refused_focus_keeps_a_local_chat() {
    exercise(Fault::Focus, false, false);
}
#[test]
fn directory_faults_during_editing_and_live_turns() {
    for fault in [Fault::Refused, Fault::Empty, Fault::Late, Fault::Focus] {
        for running in [false, true] {
            exercise(fault, running, true);
        }
    }
}

#[test]
fn a_failed_family_read_cannot_close_the_session_during_mount() {
    let calls = TabCalls {
        no_approvals: true,
        outage: Some(Peer {
            fault: Fault::Refused,
            running: false,
            away: true,
            lists: 0,
            faults: 0,
            unavailable: 0,
            hold_list: false,
        }),
        ..Default::default()
    };
    shell(calls, move |ui, _, history, _| {
        let weak = ui.weak();
        let mut checked = false;
        let settled = Rc::new(Cell::new(false));
        ui.app.on_headless_frame(move |cx, frame| {
            let ui = weak.upgrade().unwrap();
            let text = frame.text();
            assert!(
                matches!(&*ui.route(),Route::Session{id} if id.as_str()==FIRST),
                "lost mounted session: {text}"
            );
            if !checked && text.contains("Transcript ses_one") {
                checked = true;
                let sync = ui.data.session_sync(&FIRST.into(), true);
                let complete = settled.clone();
                ui.app.spawn(sync, move |cx, result| {
                    assert!(result.is_ok(), "family read failed: {result:?}");
                    complete.set(true);
                    cx.app().request_redraw();
                });
            } else if settled.get() {
                assert!(ui.tabs.open_ids(&ui).iter().any(|id| id == FIRST));
                assert!(text.contains("Transcript ses_one"));
                assert_eq!(history.lock().unwrap().focus, [FIRST]);
                cx.quit();
            }
        });
    });
}
