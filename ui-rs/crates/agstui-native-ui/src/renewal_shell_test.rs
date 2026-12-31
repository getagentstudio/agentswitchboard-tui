use super::{
    FIRST, TabCalls,
    dialog_input::{shell, type_text},
};
use std::time::Duration;

#[derive(Debug, Default)]
pub(super) struct Script {
    pub(super) running: bool,
    pub(super) end: Option<&'static str>,
    pub(super) removed: bool,
    pub(super) membership_checks: usize,
    pub(super) refuse_next: bool,
}

#[test]
fn idle_chat_survives_three_renewals_then_sends_once() {
    exercise(false, false, false);
}
#[test]
fn refused_twice_keeps_the_draft_until_a_fresh_enter() {
    exercise(true, false, false);
}
#[test]
fn a_complete_list_without_the_refused_chat_stops_retries() {
    exercise(true, true, false);
}
#[test]
fn a_running_turn_survives_renewal_without_duplicate_text() {
    exercise(false, false, true);
}

pub(super) fn running_reply(rpc: &serde_json::Value, calls: &mut TabCalls) -> Option<String> {
    use serde_json::json;
    let target = &rpc["params"]["arguments"]["target"];
    match rpc["params"]["name"].as_str()? {
        "events_observe" => {
            calls.observations.push(FIRST.into());
            let baseline = json!({"phase":"history","cursor":{"epoch":"9","sequence":"1"},"record":{"sequence":1,"event":{"kind":"turnBaseline","openTurnId":"live"}}});
            let events = format!(
                "event: item\ndata: {baseline}\n\nevent: snapshotEnd\ndata: {{\"cursor\":{{\"epoch\":\"9\",\"sequence\":\"1\"}}}}\n\n"
            );
            Some(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{events}\r\n",
                events.len()
            ))
        }
        "session_read_page" => {
            calls.pages.push(FIRST.into());
            let text = if calls.observations.len() > 1 {
                "before renewal and after renewal"
            } else {
                "before renewal"
            };
            let item = json!({"id":"a1","order":"1","firstSeenAtMs":20,"body":{"kind":"assistant","group":{"id":"g1","order":"1"},"body":{"kind":"message","text":{"text":text,"cut":false}}}});
            Some(super::tab_json(
                rpc,
                json!({"kind":"ok","target":target,"page":{
                "asOf":{"kind":"savedHistory","historyId":"book","event":if calls.observations.len()>1 {"2"}else{"1"}},"pinId":"pin",
                "messages":[{"items":[item]}],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}}),
            ))
        }
        _ => None,
    }
}

fn exercise(refused: bool, removed: bool, running: bool) {
    let count = if refused { 2 } else { 3 };
    shell(
        TabCalls {
            renewal: Script {
                running,
                ..Default::default()
            },
            no_approvals: true,
            ..Default::default()
        },
        move |ui, source, calls, clock| {
            let weak = ui.weak();
            let mut step = 0;
            let mut typed = false;
            let mut waiting = false;
            let mut submitted = false;
            let mut tried = false;
            let mut checked = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                if !refused {
                    assert!(!text.contains("Connection lost"), "{text}");
                    assert!(!matches!(
                        source.connection(),
                        agstui_driving_core::ChatConnection::Lost { .. }
                    ));
                }
                let draft = || {
                    ui.textarea
                        .borrow()
                        .as_ref()
                        .map(|area| area.text())
                        .unwrap_or_default()
                };
                let observations = calls.lock().unwrap().observations.len();
                if running
                    && step == 1
                    && observations == 2
                    && source.connection().live()
                    && text.contains("esc interrupt")
                    && text.contains("before renewal and after renewal")
                {
                    assert_eq!(text.matches("before renewal").count(), 1);
                    assert_eq!(text.matches("after renewal").count(), 1);
                    cx.quit();
                    return;
                }
                if submitted {
                    let peer = calls.lock().unwrap();
                    if !peer.actions.is_empty() {
                        assert_eq!(peer.action_targets, [FIRST]);
                        assert_eq!(peer.actions[0]["parts"][0]["text"], "send once");
                        assert_eq!(observations, count + 1);
                        cx.quit();
                    }
                    return;
                }
                if waiting {
                    if text.contains("This chat isn't available to you any more.") {
                        assert!(removed);
                        assert_eq!(draft(), "send once");
                        assert_eq!(observations, 1);
                        assert_eq!(calls.lock().unwrap().renewal.membership_checks, 1);
                        if checked {
                            cx.quit();
                            return;
                        }
                        checked = true;
                        clock.advance(Duration::from_secs(60));
                    } else if !source.connection().live()
                        && !matches!(
                            source.connection(),
                            agstui_driving_core::ChatConnection::Returning { .. }
                        )
                    {
                        if refused {
                            if !text.contains("This chat can't be read right now. Trying again.") {
                                cx.app().request_redraw();
                                return;
                            }
                            assert_eq!(draft(), "send once");
                            assert!(calls.lock().unwrap().actions.is_empty());
                            if !tried {
                                tried = true;
                                cx.app().defer(move |_| {
                                    ui.keymap.dispatch("prompt.submit", None);
                                });
                                return;
                            }
                        }
                        clock.advance(Duration::from_secs(1));
                    } else if source.connection().live()
                        && text.contains("Transcript ses_one")
                        && observations == count + 1
                        && (!text.contains("esc interrupt") && !text.contains("Ready"))
                    {
                        assert_eq!(text.matches("Transcript ses_one").count(), 1);
                        assert_eq!(draft(), "send once");
                        submitted = true;
                        cx.app().defer(move |_| {
                            ui.keymap.dispatch("prompt.submit", None);
                        });
                    } else if !running
                        && !refused
                        && source.connection().live()
                        && observations == step + 1
                        && (!text.contains("esc interrupt") && !text.contains("Ready"))
                    {
                        waiting = false;
                    }
                    cx.app().request_redraw();
                    return;
                }
                if !(text.contains("esc interrupt") == running)
                    || !ui.local.catalog_ready()
                    || observations != step + 1
                {
                    return;
                }
                if running && !text.contains("before renewal") {
                    return;
                }
                if !typed {
                    typed = true;
                    cx.app().defer(move |cx| type_text(cx.app(), "send once"));
                    return;
                }
                if draft() != "send once" {
                    return;
                }
                if !refused {
                    clock.advance(Duration::from_secs(270));
                }
                step += 1;
                waiting = true;
                let mut peer = calls.lock().unwrap();
                peer.renewal.end = Some(if refused { "notAdmitted" } else { "stop" });
                peer.renewal.removed = removed;
                peer.renewal.refuse_next = refused && !removed;
                drop(peer);
                let client = source.clone();
                cx.app().spawn(
                    async move {
                        client.refresh_sessions().await;
                    },
                    |_, ()| {},
                );
            });
        },
    );
}

#[test]
fn close_without_a_turn_end_removes_the_spinner_and_interrupt_hint() {
    use opentui::input::{Event, KeyEvent};
    super::dialog_input::shell_width(
        TabCalls {
            renewal: Script {
                running: true,
                ..Default::default()
            },
            no_approvals: true,
            ..Default::default()
        },
        opencode_tui::Route::Session { id: FIRST.into() },
        76,
        |ui, source, calls, _| {
            let weak = ui.weak();
            let mut sent = false;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                if !sent && text.contains("esc interrupt") && ui.local.catalog_ready() {
                    assert!(ui.tabs.status(&ui, FIRST).runs());
                    sent = true;
                    cx.app().defer(|cx| {
                        type_text(cx.app(), "/close");
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()));
                    });
                } else if sent && text.contains("Chat closed. Enter to reopen.") {
                    assert!(calls.lock().unwrap().closed);
                    assert!(source.chat_closed(FIRST));
                    assert!(!ui.tabs.status(&ui, FIRST).runs(), "{text}");
                    assert!(!text.contains("esc interrupt"), "{text}");
                    cx.quit();
                }
            });
        },
    );
}
