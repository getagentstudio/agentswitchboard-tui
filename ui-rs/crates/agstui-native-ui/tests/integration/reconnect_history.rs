//! Observe complete native frames across the same epoch gap as history-reset.
use super::relay_server::{self, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opencode_tui::Tui;
use opentui::{
    app::{App, AppProxy},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::Arc,
};

const REPLACEMENT: &str = "Fixture history from replacement snapshot";
const BANNER: &str = "Connection lost.";

struct ReplacedOnScroll {
    older_reply: super::list_order::ListGate,
    replaced: bool,
    fresh_reads: usize,
}

impl relay_server::Script for ReplacedOnScroll {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_approvals_list" => return Some(json!({"status":"ready","items":[]})),
            "session_read_page" => {}
            _ => return None,
        }
        let selector = &args["selector"];
        if selector["kind"] == "olderThan" {
            assert!(!self.replaced);
            assert_eq!(selector["before"], "41");
            self.older_reply.hold_next("session_read_page");
            self.replaced = true;
            return Some(
                json!({"kind":"startAgain","target":args["target"],"reason":"historyReplaced"}),
            );
        }
        assert_eq!(selector["kind"], "newest");
        let (history, first, last, older) = if self.replaced {
            self.fresh_reads += 1;
            ("h2", 1, 50, json!({"kind":"exhausted"}))
        } else {
            ("h1", 41, 100, json!({"kind":"more","from":"41"}))
        };
        let messages = (first..=last).map(|id| {
            json!({"items":[{"id":format!("m{id}"),"order":id.to_string(),"firstSeenAtMs":10,
                "body":{"kind":"assistant","group":{"id":format!("g{id}"),"order":id.to_string()},
                "body":{"kind":"message","text":{"text":format!("{history} passage {id}"),"cut":false}}}}]})
        }).collect::<Vec<_>>();
        Some(json!({"kind":"ok","target":args["target"],"page":{
            "asOf":{"kind":"savedHistory","historyId":history,"event":last.to_string()},
            "pinId":format!("pin-{history}"),"messages":messages,"older":older,"newer":{"kind":"exhausted"}
        }}))
    }
}

#[test]
fn scrolling_into_replaced_history_reloads_without_splicing_or_toasting() {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (stream, relay) = UnixStream::pair().unwrap();
    // The host may prefetch at a turn boundary before its first paint.
    // Only let the replacement arrive after the user has seen and scrolled h1.
    let gate = super::list_order::ListGate::page_after_follow(&app);
    gate.allow_reply();
    let older_reply = gate.clone();
    let server = std::thread::spawn(move || {
        let mut peer = ReplacedOnScroll {
            older_reply: older_reply.clone(),
            replaced: false,
            fresh_reads: 0,
        };
        relay_server::serve_ordered(
            relay,
            Arc::default(),
            false,
            None,
            Some(&mut peer),
            Some(older_reply),
        );
        peer
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let result = run_with_stream(
        app,
        stream,
        CliOptions {
            session: Some(relay_server::SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |ui| {
            let weak = ui.weak();
            let id = adapter_api::generated::SessionID::from(relay_server::SESSION.to_owned());
            let mut scrolling = false;
            let mut settled = 0;
            let mut budget = 600;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let screen = frame.text();
                assert!(
                    budget > 0,
                    "scrolling={scrolling}, settled={settled}: {screen}"
                );
                budget -= 1;
                cx.app().request_redraw();
                if let Some(notice) = ui.toasts.current() {
                    assert_ne!(
                        notice.variant,
                        opencode_tui_ui::toast::Variant::Error,
                        "{}",
                        notice.message
                    );
                }
                if !scrolling {
                    if !screen.contains("h1 passage 100") {
                        return;
                    }
                    scrolling = true;
                }
                let (rows, more) = ui.data.read(|state| {
                    let rows = state
                        .messages(&id)
                        .iter()
                        .map(|row| serde_json::to_value(row).unwrap())
                        .filter(|row| row["type"] != "idle")
                        .collect::<Vec<_>>();
                    (rows, state.has_more_messages(&id))
                });
                let replaced = rows
                    .iter()
                    .any(|row| row["id"].as_str().unwrap().starts_with("saved:h2:"));
                if !replaced && settled == 0 {
                    if more && budget % 3 == 0 {
                        let release = gate.clone();
                        cx.app().defer(move |_| {
                            ui.keymap.dispatch("session.page.up", None);
                            release.allow_reply();
                        });
                    }
                    return;
                }
                assert_eq!(rows.len(), 50, "mixed or incomplete replacement: {screen}");
                for (index, row) in rows.iter().enumerate() {
                    let number = index + 1;
                    assert_eq!(row["id"], format!("saved:h2:group:g{number}"));
                    assert_eq!(row["content"][0]["text"], format!("h2 passage {number}"));
                }
                assert!(!more);
                if settled == 0 && !screen.contains("h2 passage") {
                    return;
                }
                assert!(
                    screen.contains("h2 passage") && !screen.contains("h1 passage"),
                    "{screen}"
                );
                settled += 1;
                if settled == 25 {
                    seen.set(true);
                    cx.quit();
                }
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(peer.replaced && peer.fresh_reads > 0 && done.get());
}

struct Reset(u32, UnixStream);
impl Reset {
    fn send(self) {
        let Self(id, mut relay) = self;
        let event = "event: gap\ndata: {\"cursor\":{\"epoch\":\"9\",\"sequence\":\"1\"},\"reason\":\"epoch\"}\n\n";
        let payload = format!("{:x}\r\n{event}\r\n0\r\n\r\n", event.len());
        let mut frame = id.to_le_bytes().to_vec();
        frame.push(2);
        frame.extend(u32::try_from(payload.len()).unwrap().to_le_bytes());
        frame.extend(payload.as_bytes());
        frame.extend(id.to_le_bytes());
        frame.extend([3, 0, 0, 0, 0]);
        relay.write_all(&frame).unwrap();
    }
}
struct Peer {
    proxy: AppProxy,
    pages: usize,
    watches: usize,
    choices: super::selection_relay::Peer,
    picked: bool,
    changed: bool,
}
impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn watch_opened(&mut self, id: u32, relay: &UnixStream) {
        self.watches += 1;
        if self.watches == 1 {
            assert!(
                self.proxy
                    .send(Reset(id, relay.try_clone().unwrap()))
                    .is_ok()
            );
        }
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        if self.picked && name == "session_settings_change" {
            assert_eq!(self.watches, 2);
            assert!(!self.changed);
            assert_eq!(args["model"], "opus-id");
            assert_eq!(args["effort"], "xhigh");
            assert!(args["mode"].is_null());
            self.changed = true;
            return Some(
                json!({"current":{"model":"opus-id","mode":"code","effort":"xhigh"},"applied":{"model":"opus-id","effort":"xhigh"}}),
            );
        }
        if self.changed && name == "session_capabilities" {
            let mut response = self.choices.reply(name, args)?;
            response["current"] = json!({"model":"opus-id","mode":"code","effort":"xhigh"});
            return Some(response);
        }
        if name == "session_approvals_list" {
            return Some(json!({"status":"ready","items":[]}));
        }
        if name != "session_read_page" {
            return self.choices.reply(name, args);
        }
        self.pages += 1;
        let first = self.pages == 1;
        let history = if first { "before" } else { "after" };
        let count = if first { 60 } else { 1 };
        let messages=(1..=count).map(|i|{
            let text=if first{format!("Message #{i} of the numbered history.")}else{REPLACEMENT.to_owned()};
            json!({"items":[{"id":format!("{history}-{i}"),"order":i.to_string(),"firstSeenAtMs":10,
            "body":{"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}}}]})
        }).collect::<Vec<_>>();
        Some(
            json!({"kind":"ok","target":args["target"],"page":{"asOf":{"kind":"savedHistory","historyId":history,"event":count.to_string()},"pinId":"pin",
            "messages":messages,"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}}),
        )
    }
}
#[test]
fn reconnect_never_draws_two_histories_in_a_native_frame() {
    reconnect(false);
}

#[test]
fn reconnect_keeps_explicit_model_and_effort_until_send() {
    reconnect(true);
}

fn reconnect(picked: bool) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let sent = relay_server::prompt_count(&app);
    let proxy = app.proxy();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = Peer {
            proxy: proxy.clone(),
            picked,
            changed: false,
            pages: 0,
            watches: 0,
            choices: super::selection_relay::Peer::new(super::selection_relay::Choice::Open, proxy),
        };
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let reset = Rc::new(RefCell::new(None));
    let arrived = reset.clone();
    app.on_message(move |cx, reset: &Reset| {
        arrived.replace(Some(Reset(reset.0, reset.1.try_clone().unwrap())));
        cx.app().request_redraw();
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        Arc::new(ManualLinkClock::new()),
        None,
        |tui: &Rc<Tui>| {
            let mut phase = 0;
            let weak = tui.weak();
            let _watchdog = tui
                .app
                .set_timeout(std::time::Duration::from_secs(5), |cx| {
                    let frame = cx.app().capture().unwrap();
                    for y in 0..frame.height {
                        eprintln!("{}", frame.row(y));
                    }
                    cx.quit();
                });
            tui.app.on_headless_frame(move |cx, frame| {
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                if screen.contains(REPLACEMENT) {
                    assert!(!screen.contains("Message #"), "mixed histories: {screen}");
                    assert!(phase >= 4);
                    if phase == 4 && !screen.contains(BANNER) && screen.contains("high") {
                        phase += 1;
                        let tui = weak.upgrade().unwrap();
                        cx.app().defer(move |_| {
                            tui.keymap.dispatch("variant.list", None);
                        });
                        return;
                    }
                }
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") => &["enter"],
                    1 if picked
                        && screen.contains("Message #60")
                        && screen.contains("Sonnet 4")
                        && screen.contains("high")
                        && reset.borrow().is_some() =>
                    {
                        phase = 8;
                        let tui = weak.upgrade().unwrap();
                        cx.app().defer(move |_| {
                            let mut next = tui.local.current().unwrap();
                            next.model_id = "opus-id".into();
                            tui.local.toggle_favorite(&next);
                            tui.keymap.dispatch("model.cycle_favorite", None);
                            tui.keymap.dispatch("variant.cycle", None);
                        });
                        return;
                    }
                    8 if screen.contains("Opus") && screen.contains("xhigh") => {
                        reset.take().unwrap().send();
                        phase = 2;
                        return;
                    }
                    1 if !picked && screen.contains("Message #60") && reset.borrow().is_some() => {
                        reset.take().unwrap().send();
                        phase += 1;
                        return;
                    }
                    2 if screen.contains(BANNER) && screen.contains("Message #60") => {
                        &["ctrl+p", "r", "e", "c", "o", "n", "n", "e", "c", "t"]
                    }
                    3 if screen.contains("Reconnect") => &["enter"],
                    5 if screen.contains("Select variant") => &["escape"],
                    6 if screen.contains(REPLACEMENT) && !screen.contains("Select variant") => {
                        assert!(screen.contains("high"), "{screen}");
                        if picked {
                            assert!(
                                screen.contains("Opus") && screen.contains("xhigh"),
                                "{screen}"
                            );
                        }
                        &["g", "o", "enter"]
                    }
                    7 if sent.get() == 1
                        && (!screen.contains("esc interrupt") && !screen.contains("Ready"))
                        && screen.contains(REPLACEMENT) =>
                    {
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                phase += 1;
                cx.app().defer(move |cx| {
                    for key in keys {
                        cx.app()
                            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                    }
                });
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert_eq!((peer.pages, peer.watches), (2, 2));
    assert_eq!(peer.changed, picked);
    assert_eq!(peer.choices.prompts, 1);
    assert!(done.get());
}
