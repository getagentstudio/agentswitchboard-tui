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
const BANNER: &str = "Refresh · Reconnect";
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
        if name == "session_approvals_list" {
            return Some(json!({"status":"ready","items":[]}));
        }
        if name != "session_read_page" {
            return None;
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
    let app = App::headless(Default::default()).unwrap();
    let proxy = app.proxy();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut peer = Peer {
            proxy,
            pages: 0,
            watches: 0,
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
            tui.app.on_headless_frame(move |cx, frame| {
                let screen = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                if screen.contains(REPLACEMENT) {
                    assert!(!screen.contains("Message #"), "mixed histories: {screen}");
                    assert_eq!(phase, 4);
                    if !screen.contains(BANNER) {
                        seen.set(true);
                        cx.quit();
                    }
                    return;
                }
                let keys: &[&str] = match phase {
                    0 if screen.contains("Native test") => &["enter"],
                    1 if screen.contains("Message #60") && reset.borrow().is_some() => {
                        reset.take().unwrap().send();
                        phase += 1;
                        return;
                    }
                    2 if screen.contains(BANNER) && screen.contains("Message #60") => {
                        &["ctrl+p", "r", "e", "c", "o", "n", "n", "e", "c", "t"]
                    }
                    3 if screen.matches("Reconnect").count() > 1 => &["enter"],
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
    assert!(done.get());
}
