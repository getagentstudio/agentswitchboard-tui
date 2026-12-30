//! The native shell follows the original chat across an outage with no recovery key.
use super::{
    relay_server::{self, WORKSPACE},
    watched_turn::Follow,
};
use agentstudio_link_core::{LinkClock, LinkInstant, LinkSleep};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_stream};
use opentui::{
    app::{App, AppProxy},
    input::{Event, KeyEvent},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct Retry(Duration);
struct ReadingApprovals;
struct ColdReadAfterSubmit(usize);
struct Outage {
    clock: ManualLinkClock,
    proxy: AppProxy,
    away: AtomicBool,
    answered: AtomicBool,
}
impl LinkClock for Outage {
    fn now(&self) -> LinkInstant {
        self.clock.now()
    }
    fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }
    fn sleep_until(&self, at: LinkInstant) -> LinkSleep {
        let mut sleep = self.clock.sleep_until(at);
        let delay = at.as_millis().saturating_sub(self.clock.now().as_millis());
        if self.away.load(Ordering::SeqCst)
            && matches!(delay, 1000 | 2000 | 4000 | 8000 | 16000 | 30000)
        {
            let mut notice = Some((self.proxy.clone(), Retry(Duration::from_millis(delay))));
            return Box::pin(std::future::poll_fn(move |cx| {
                let result = sleep.as_mut().poll(cx);
                if result.is_pending()
                    && let Some((proxy, retry)) = notice.take()
                {
                    let _ = proxy.send(retry);
                }
                result
            }));
        }
        sleep
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Turn {
    ColdCatalog,
    RestartedRouter,
    Idle,
    Running,
    Waiting,
    OpenBox,
    Ended,
}
struct Peer {
    timer: Arc<Outage>,
    turn: Turn,
    first: bool,
    failed: usize,
    lists: usize,
    restarted_reads: usize,
    submitted: bool,
    cold_reads_after_submit: usize,
    loaded_reads_after_answer: usize,
    gate: Option<std::sync::mpsc::Receiver<()>>,
}
impl relay_server::Script for Peer {
    fn take_hold(&mut self) -> bool {
        false
    }
    fn watch_opened(&mut self, id: u32, relay: &UnixStream) {
        if self.first
            || (self.turn == Turn::RestartedRouter && !self.timer.away.load(Ordering::SeqCst))
        {
            self.first = false;
            assert!(
                self.timer
                    .proxy
                    .send(Follow {
                        id,
                        relay: relay.try_clone().unwrap(),
                        sequence: 1
                    })
                    .is_ok()
            );
        }
    }
    fn baseline(&self) -> Option<Value> {
        let running = if self.first {
            matches!(self.turn, Turn::Ended | Turn::OpenBox)
        } else {
            matches!(self.turn, Turn::Running | Turn::Waiting | Turn::OpenBox)
        };
        Some(json!({"kind":"turnBaseline","openTurnId":running.then_some("observed")}))
    }
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        if name == "session_command_submit" && self.turn == Turn::RestartedRouter {
            assert!(!self.submitted);
            let action = &args["request"]["action"];
            assert_eq!(action["kind"], "autoPrompt");
            assert_eq!(action["parts"][0]["text"], "tulip");
            self.submitted = true;
            return Some(json!({"commandId":args["request"]["requestId"],
                "outcome":{"kind":"onRecord","receipt":1}}));
        }
        if name == "session_read_page" && self.turn == Turn::RestartedRouter {
            let after = self.timer.now_unix_ms() > 0;
            let run = if after { "second" } else { "first" };
            let text = if after {
                "Native transcript after restart"
            } else {
                "Native transcript"
            };
            return Some(json!({"kind":"ok","target":args["target"],"page":{
                "asOf":{"kind":"inMemoryRun","routerRunId":run,"event":"1"},"pinId":run,
                "messages":[{"items":[{"id":run,"order":"1","firstSeenAtMs":1,"body":{
                    "kind":"user","body":{"kind":"message","sender":"reader","text":{"text":text,"cut":false}}
                }}]}],"older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}
            }}));
        }
        if name == "events_observe" && self.timer.away.load(Ordering::SeqCst) {
            self.failed += 1;
            return Some(json!({"kind":"unavailable","mcpResult":"error","message":"daemon away"}));
        }
        if name == "session_capabilities"
            && matches!(self.turn, Turn::ColdCatalog | Turn::RestartedRouter)
        {
            let answered = self.timer.answered.load(Ordering::SeqCst);
            if answered {
                self.loaded_reads_after_answer += 1;
            }
            let cold = self.timer.now_unix_ms() > 0 && !answered;
            let mut caps = json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo",
                "current":{"mode":"manual","model":"haiku"},"modes":[{"id":"manual","name":"Manual"}],
                "models":[{"id":"haiku","name":"Haiku 5.5","efforts":[]}],"skills":[],"commands":[],
                "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
                "can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}});
            if cold {
                caps["current"] = json!({"mode":"default","model":"default"});
                if self.turn == Turn::RestartedRouter {
                    self.restarted_reads += 1;
                    if self.submitted {
                        self.cold_reads_after_submit += 1;
                        assert!(
                            self.timer
                                .proxy
                                .send(ColdReadAfterSubmit(self.cold_reads_after_submit))
                                .is_ok()
                        );
                    }
                    caps["state"] = json!("notLoaded");
                    caps["current"] = json!({});
                }
                caps["modes"] = json!([]);
                caps["models"] = json!([]);
            }
            return Some(caps);
        }
        if name == "session_approvals_list" {
            self.lists += 1;
            if self.timer.now_unix_ms() > 0
                && !self.timer.away.load(Ordering::SeqCst)
                && let Some(gate) = self.gate.take()
            {
                assert!(self.timer.proxy.send(ReadingApprovals).is_ok());
                let _ = gate.recv();
            }
            let items = if self.turn == Turn::OpenBox
                || self.turn == Turn::Waiting && self.timer.clock.now_unix_ms() > 0
            {
                json!([{"kind":"providerApproval","requestId":"permission","title":"Read after restart","options":[{"id":1,"label":"Once","effect":"allow","lasts":"thisRequest","allowAlways":false}]}])
            } else {
                json!([])
            };
            return Some(json!({"status":"ready","items":items}));
        }
        None
    }
}
fn exercise(turn: Turn, seconds: u64) {
    exercise_width(turn, seconds, 120);
}
fn exercise_width(turn: Turn, seconds: u64, width: u16) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(opentui::app::HeadlessOptions {
        width,
        height: 36,
        ..Default::default()
    })
    .unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let (ui, relay) = UnixStream::pair().unwrap();
    let timer = Arc::new(Outage {
        clock: ManualLinkClock::new(),
        proxy: app.proxy(),
        away: AtomicBool::new(false),
        answered: AtomicBool::new(false),
    });
    let (release, gate) = std::sync::mpsc::channel();
    let mut peer = Peer {
        gate: Some(gate),
        timer: timer.clone(),
        turn,
        first: true,
        failed: 0,
        lists: 0,
        restarted_reads: 0,
        submitted: false,
        cold_reads_after_submit: 0,
        loaded_reads_after_answer: 0,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let follow = Rc::new(RefCell::new(None));
    let opened = follow.clone();
    app.on_message(move |cx, event: &Follow| {
        opened.replace(Some(Follow {
            id: event.id,
            relay: event.relay.try_clone().unwrap(),
            sequence: 1,
        }));
        cx.app().request_redraw();
    });
    let cold_reads = Rc::new(std::cell::Cell::new(0));
    let observed = cold_reads.clone();
    app.on_message(move |cx, read: &ColdReadAfterSubmit| {
        observed.set(read.0);
        cx.app().request_redraw();
    });
    let next = Rc::new(RefCell::new(None));
    let delays = next.clone();
    app.on_message(move |cx, event: &Retry| {
        delays.replace(Some(event.0));
        cx.app().request_redraw();
    });
    let returning_now = Rc::new(std::cell::Cell::new(false));
    let reading = returning_now.clone();
    app.on_message(move |cx, _: &ReadingApprovals| {
        reading.set(true);
        cx.app().request_redraw();
    });
    let confirmed = Rc::new(std::cell::Cell::new(false));
    let done = confirmed.clone();
    let clock = timer.clone();
    run_with_stream(
        app,
        ui,
        CliOptions {
            session: None,
            machine: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        timer,
        None,
        |tui| {
            let mut phase = 0;
            let abort = release.clone();
            let mut release = Some(release);
            tui.app.set_timeout(Duration::from_secs(5), move |cx| {
                let _ = abort.send(());
                let frame = cx.app().capture().unwrap();
                for y in 0..frame.height {
                    eprintln!("{}", frame.row(y).trim_end());
                }
                cx.quit();
            });
            let window = tui.weak();
            tui.app.on_headless_frame(move |cx, frame| {
                let raw = (0..frame.height).map(|y| frame.row(y)).collect::<String>();
                let busy = raw.contains("esc interrupt");
                let ready = !raw.contains("Ready") && !raw.contains("esc interrupt");
                let waiting = raw.contains("asks: approval needed");
                let lost = raw.contains("Connection lost.");
                let returning = returning_now.replace(false);
                if returning {
                    assert!(
                        !raw.contains("esc interrupt") && !waiting && !raw.contains("Allow once"),
                        "{raw}"
                    );
                    if let Some(send) = release.take() {
                        send.send(()).unwrap();
                    }
                }
                match phase {
                    8 if raw.contains("draft") && lost && raw.contains("Not connected") => {
                        phase = 9;
                        let ui = window.upgrade().unwrap();
                        cx.app().defer(move |_| ui.toasts.dismiss());
                    }
                    9 if raw.contains("draft") && lost && !raw.contains("Not connected") => {
                        phase = 2;
                        cx.app().request_redraw();
                    }
                    2 if turn == Turn::Idle && lost && !raw.contains("draft") => {
                        phase = 8;
                        cx.app().defer(|cx| {
                            for key in ["d", "r", "a", "f", "t", "enter"] {
                                cx.app()
                                    .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    0 if raw.contains("Native test") => {
                        phase = 1;
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("enter").unwrap()))
                        });
                    }
                    1 if turn == Turn::OpenBox && busy && waiting && follow.borrow().is_some() => {
                        phase = 4;
                        cx.app()
                            .defer(|cx| crate::shell_schedule::tap_word(cx.app(), "asks:"));
                    }
                    4 if raw.contains("Read after restart") && raw.contains("Allow once") => {
                        phase = 2;
                        clock.away.store(true, Ordering::SeqCst);
                        follow.take().unwrap().lose_link();
                    }
                    1 if turn != Turn::OpenBox
                        && raw.contains("Native transcript")
                        && follow.borrow().is_some()
                        && (!matches!(turn, Turn::ColdCatalog | Turn::RestartedRouter)
                            || raw.contains("Manual") && raw.contains("Haiku 5.5"))
                        && if turn == Turn::Ended { busy } else { ready } =>
                    {
                        phase = 2;
                        clock.away.store(true, Ordering::SeqCst);
                        follow.take().unwrap().lose_link();
                    }
                    2 if (turn == Turn::OpenBox && raw.contains("The connection is lost."))
                        || (turn != Turn::OpenBox && lost) =>
                    {
                        if turn == Turn::OpenBox {
                            assert!(
                                raw.contains("Read after restart") && !raw.contains("Allow once"),
                                "{raw}"
                            );
                        } else {
                            assert!(
                                raw.contains("Native transcript")
                                    && !waiting
                                    && !raw.contains("Interrupt turn"),
                                "{}",
                                frame.text()
                            );
                        }
                        if let Some(delay) = next.take() {
                            let left = Duration::from_secs(seconds)
                                .saturating_sub(Duration::from_millis(clock.now_unix_ms()));
                            if left <= delay {
                                // At a tie the peer is back when the dial wakes.
                                clock.away.store(false, Ordering::SeqCst);
                                clock.clock.advance(delay);
                                phase = 3;
                            } else {
                                clock.clock.advance(delay);
                            }
                        }
                    }
                    3 if turn == Turn::OpenBox
                        && raw.contains("Read after restart")
                        && raw.contains("Allow once")
                        && !raw.contains("connection is lost")
                        && !returning =>
                    {
                        done.set(true);
                        cx.quit();
                    }
                    3 if !lost
                        && !returning
                        && raw.contains("Native transcript")
                        && match turn {
                            Turn::RestartedRouter => {
                                raw.contains("Native transcript after restart")
                                    && raw.contains("Claude · Last known · Manual · Haiku 5.5")
                                    && window
                                        .upgrade()
                                        .unwrap()
                                        .local
                                        .model_info(&opencode_local::model_pref::Model::new(
                                            "claude", "haiku",
                                        ))
                                        .is_some()
                                    && !raw.contains("default (unavailable)")
                                    && !busy
                            }
                            Turn::ColdCatalog => {
                                // The recovery notice occupies the status row in place of Ready.
                                let label = "Last known · Manual · Haiku 5.5";
                                (0..frame.height).any(|y| frame.row(y).trim() == label)
                                    && (0..frame.height).any(|y| {
                                        frame.row(y).contains(&format!("Claude · {label}"))
                                    })
                                    && raw.matches(label).count() == 2
                                    && !busy
                                    && !raw.contains("Current Mode")
                                    && !raw.contains("agent's own choice")
                            }
                            Turn::Running => busy && !waiting,
                            Turn::OpenBox => false,
                            Turn::Waiting => busy && waiting,
                            Turn::Idle | Turn::Ended => ready && !busy && !waiting,
                        } =>
                    {
                        if turn == Turn::RestartedRouter {
                            phase = 10;
                            let ui = window.upgrade().unwrap();
                            cx.app().defer(move |_| {
                                ui.keymap.dispatch("model.list", None);
                            });
                            return;
                        }
                        if turn == Turn::Idle {
                            assert!(
                                raw.contains("draft")
                                    && !raw.contains("Not connected")
                                    && !raw.contains("Not sent"),
                                "{raw}"
                            );
                        }
                        done.set(true);
                        cx.quit();
                    }
                    10 if raw.contains("Search models")
                        && (0..frame.height).any(|y| {
                            let line = frame.row(y);
                            line.trim_end().ends_with("Haiku 5.5") && !line.contains("Last known")
                        }) =>
                    {
                        phase = 11;
                        cx.app().defer(|cx| {
                            cx.app()
                                .dispatch(Event::Key(KeyEvent::from_shortcut("escape").unwrap()))
                        });
                    }
                    11 if !window.upgrade().unwrap().dialogs.is_open()
                        && raw.contains("Claude · Last known · Manual · Haiku 5.5")
                        && raw.contains("Native transcript after restart")
                        && follow.borrow().is_some() =>
                    {
                        phase = 12;
                        cx.app().defer(|cx| {
                            for key in ["t", "u", "l", "i", "p", "enter"] {
                                cx.app().dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()));
                            }
                        });
                    }
                    // The prompt and turn start both refresh choices. Neither may
                    // observe the loaded report reserved for turn completion.
                    12 if cold_reads.get() == 1 => {
                        phase = 13;
                        let prompt = super::scripted_gateway::prompt(2, 2, "tulip");
                        follow.borrow_mut().as_mut().unwrap().send(json!({"kind":"sessionItem","item":prompt["items"][0]}));
                    }
                    13 if raw.contains("tulip") => {
                        phase = 14;
                        follow.borrow_mut().as_mut().unwrap().send(json!({"kind":"turnActivity","activity":"running","turnId":"follow-up"}));
                    }
                    14 if busy && cold_reads.get() == 2 => {
                        phase = 15;
                        let mut answer = super::scripted_gateway::answer(3, 3, "Live answer after restart");
                        answer["items"][0]["turn"] = json!("follow-up");
                        follow.borrow_mut().as_mut().unwrap().send(json!({"kind":"sessionItem","item":answer["items"][0]}));
                    }
                    15 if busy && raw.contains("Live answer after restart") => {
                        assert!(raw.contains("Claude · Last known · Manual · Haiku 5.5"), "{raw}");
                        phase = 16;
                        clock.answered.store(true, Ordering::SeqCst);
                        follow.take().unwrap().send(json!({"kind":"turnActivity","activity":"ended","turnId":"follow-up"}));
                    }
                    16 if !busy && raw.contains("Live answer after restart")
                        && raw.contains("Claude · Manual · Haiku 5.5")
                        && !raw.contains("Last known") =>
                    {
                        done.set(true);
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    )
    .unwrap();
    let peer = server.join().unwrap();
    assert!(
        confirmed.get(),
        "{turn:?}, {seconds}s, {} failed dials, submitted={}, cold reads={}, live reads={}",
        peer.failed,
        peer.submitted,
        peer.cold_reads_after_submit,
        peer.loaded_reads_after_answer
    );
    if turn == Turn::RestartedRouter {
        assert!(peer.restarted_reads > 0);
        assert!(peer.submitted);
        assert_eq!(peer.cold_reads_after_submit, 2);
        assert_eq!(peer.loaded_reads_after_answer, 1);
    }
    assert!(peer.lists > 0);
    assert_eq!(peer.failed > 0, seconds > 1);
    eprintln!("returned {turn:?} after {seconds}s without manual reconnect");
}
#[test]
fn daemon_return_idle() {
    exercise_width(Turn::Idle, 1, 38);
    for seconds in [1, 6, 46, 55, 180] {
        exercise(Turn::Idle, seconds);
    }
}
#[test]
fn daemon_return_running() {
    for seconds in [1, 6, 46, 55, 180] {
        exercise(Turn::Running, seconds);
    }
}
#[test]
fn daemon_return_waiting() {
    for seconds in [1, 6, 46, 55, 180] {
        exercise(Turn::Waiting, seconds);
    }
}
#[test]
fn daemon_return_ended() {
    for seconds in [1, 6, 46, 55, 180] {
        exercise(Turn::Ended, seconds);
    }
}

#[test]
fn daemon_return_preserves_open_box_without_manual_reconnect() {
    exercise(Turn::OpenBox, 55);
}

#[test]
fn cold_catalog_shows_the_same_last_report_in_both_places() {
    exercise(Turn::ColdCatalog, 6);
}

#[test]
fn router_restart_preserves_last_known_footer() {
    exercise(Turn::RestartedRouter, 6);
}
