use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::{App, HeadlessOptions},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct History {
    newest_after_hit: Arc<AtomicUsize>,
    pages_after_hit: Arc<AtomicUsize>,
    opened: bool,
    wrapped: bool,
}
impl relay_server::Script for History {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_approvals_list" => return Some(json!({"status":"ready","items":[]})),
            "session_read_page" => {}
            _ => return None,
        }
        if self.opened {
            self.pages_after_hit.fetch_add(1, Ordering::SeqCst);
        }
        let (range, newer) = match args["selector"]["kind"].as_str() {
            Some("newest") => {
                if self.opened {
                    self.newest_after_hit.fetch_add(1, Ordering::SeqCst);
                }
                (461..=520, json!({"kind":"exhausted"}))
            }
            Some("around") => {
                assert_eq!(args["selector"]["hit"]["itemId"], "m120");
                self.opened = true;
                (117..=123, json!({"kind":"more","from":"123"}))
            }
            Some("olderThan") => {
                let Some(before) = args["selector"]["before"]
                    .as_str()
                    .and_then(|value| value.parse::<usize>().ok())
                else {
                    panic!("missing older page boundary")
                };
                (
                    before.saturating_sub(60).max(1)..=before - 1,
                    json!({"kind":"more","from":(before-1).to_string()}),
                )
            }
            other => panic!("unexpected selector {other:?}"),
        };
        let older = if *range.start() > 1 {
            json!({"kind":"more","from":range.start().to_string()})
        } else {
            json!({"kind":"exhausted"})
        };
        let messages:Vec<_>=range.map(|id| {
            let body = if self.wrapped && id%2==0 {
                json!({"kind":"assistant","group":{"id":format!("g{id}"),"order":id.to_string()},
                    "body":{"kind":"message","text":{"text":if id==120 {"Historical checkpoint #120 containing needle for /search search jump verification.".to_owned()} else {format!("Wterm assistant reply #{id} confirming multi-page transcript integrity.")},"cut":false}}})
            } else {
                let text = if self.wrapped { format!("Wterm user prompt #{id} verifying native TUI pagination.") } else { format!("History #{id}") };
                json!({"kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}})
            };
            json!({"items":[{"id":format!("m{id}"),"order":id.to_string(),"firstSeenAtMs":10,"body":body}]})
        }).collect();
        Some(json!({"kind":"ok","target":args["target"],"page":{
            "asOf":{"kind":"savedHistory","historyId":"book","event":"520"},"pinId":"pin",
            "messages":messages,"older":older,"newer":newer}}))
    }
}

#[test]
fn short_search_window_stays_until_explicit_latest() {
    for (width, height) in [(48, 30), (120, 36)] {
        exercise(width, height, false);
    }
}

#[test]
fn wrapped_search_reload_settles_at_the_tail_on_a_short_phone() {
    exercise(48, 24, true);
}

fn exercise(width: u16, height: u16, wrapped: bool) {
    crate::shell_schedule::one_worker!();
    let hit = if wrapped {
        "checkpoint #120"
    } else {
        "History #120"
    };
    let tail = if wrapped {
        "reply #520"
    } else {
        "History #520"
    };
    let mut settled = 0;
    {
        let app = App::headless(HeadlessOptions {
            width,
            height,
            ..Default::default()
        })
        .unwrap();
        crate::shell_schedule::schedule_ui(&app);
        let (stream, relay) = UnixStream::pair().unwrap();
        let newest = Arc::new(AtomicUsize::new(0));
        let pages = Arc::new(AtomicUsize::new(0));
        let mut history = History {
            pages_after_hit: pages.clone(),
            newest_after_hit: newest.clone(),
            opened: false,
            wrapped,
        };
        let server = std::thread::spawn(move || {
            relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut history))
        });
        let options = CliOptions {
            session: Some(SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        };
        let done = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = done.clone();
        let result = run_with_stream(
            app,
            stream,
            options,
            Arc::new(ManualLinkClock::new()),
            None,
            |ui| {
                // A tap calls to_bottom directly. Observe the post-layout command
                // separately and pass it through to OpenCode unchanged.
                use opentui::keymap::{Command, Layer};
                let dispatches = std::rc::Rc::new(std::cell::Cell::new(0));
                let counted = dispatches.clone();
                let observer =
                    ui.keymap
                        .keymap()
                        .register_layer(Layer::new().priority(20).command(Command::new(
                            "session.last",
                            move |_| {
                                counted.set(counted.get() + 1);
                                false
                            },
                        )));
                let weak = ui.weak();
                let mut phase = 0;
                let mut frames = 0;
                let mut budget = 600;
                ui.app.on_headless_frame(move |cx, frame| {
                    let _observer = &observer;
                    let ui = weak.upgrade().unwrap();
                    let text = frame.text();
                    assert!(
                        budget > 0,
                        "phase {phase}, width {width}, reads {}: {text}",
                        newest.load(Ordering::SeqCst)
                    );
                    budget -= 1;
                    cx.app().request_redraw();
                    let newer = ui.data.read(|state| state.has_newer_messages(SESSION));
                    match phase {
                        0 if text.contains(tail) => {
                            assert!(!newer);
                            cx.app().defer(move |_| {
                                ui.keymap.dispatch("switchboard.search", None);
                            });
                        }
                        1 if text.contains("Search sessions") => cx
                            .app()
                            .defer(|cx| cx.app().dispatch(Event::Paste("needle".into()))),
                        2 | 3
                            if (phase == 2 && text.contains("needle"))
                                || (phase == 3 && text.contains("match in history")) =>
                        {
                            cx.app().defer(|cx| {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                            })
                        }
                        4 if frames > 0
                            || (text.contains(hit) && text.contains("Jump to latest")) =>
                        {
                            assert!(
                                newer && text.contains(hit) && text.contains("Jump to latest"),
                                "{text}"
                            );
                            assert!(!text.contains(tail));
                            assert_eq!(newest.load(Ordering::SeqCst), 0);
                            frames += 1;
                            if frames < 5 {
                                cx.app().request_redraw();
                                return;
                            }
                            cx.app().defer(move |cx| {
                                if width == 48 {
                                    crate::shell_schedule::tap_word(cx.app(), "Jump to latest");
                                } else {
                                    ui.keymap.dispatch("session.last", None);
                                }
                            });
                        }
                        5 if settled > 0
                            || (text.contains(tail)
                                && !text.contains("Jump to latest")
                                && ui.tabs.scroll_anchor(&ui, SESSION).is_none()) =>
                        {
                            assert!(
                                text.contains(tail) && !text.contains("Jump to latest"),
                                "{text}"
                            );
                            assert!(ui.tabs.scroll_anchor(&ui, SESSION).is_none(), "{text}");
                            settled += 1;
                            if settled < 25 {
                                return;
                            }
                            assert!(!newer);
                            assert_eq!(newest.load(Ordering::SeqCst), 1);
                            if wrapped {
                                assert_eq!(dispatches.get(), 1, "one post-layout settlement");
                            }
                            assert_eq!(pages.load(Ordering::SeqCst), 1);
                            seen.set(true);
                            cx.quit();
                        }
                        _ => return,
                    }
                    phase += 1;
                });
            },
        );
        assert_eq!(result, Ok(()));
        server.join().unwrap();
        assert!(done.get());
    }
}
