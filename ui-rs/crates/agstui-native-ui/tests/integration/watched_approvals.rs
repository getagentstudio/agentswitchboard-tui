//! The actual picker, /new, follow and requests over a scripted FD 3 gateway.
use super::{
    relay_server::{self, SESSION, WORKSPACE},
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
    cell::{Cell, RefCell},
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Arrival {
    Current,
    Lost,
    Resumed,
    Settled,
    Typed,
    Empty,
    Elsewhere,
    Decision,
    Pair,
    Delayed,
    FailedOnce,
    Joining,
    LostRead,
    SlowTyping,
    LoadingTyping,
    Manual,
    Unavailable,
}

struct RetrySleep(Duration);
struct Decided;
struct TestClock {
    clock: ManualLinkClock,
    proxy: AppProxy,
    hinted: AtomicBool,
}
impl LinkClock for TestClock {
    fn now(&self) -> LinkInstant {
        self.clock.now()
    }
    fn now_unix_ms(&self) -> u64 {
        self.clock.now_unix_ms()
    }
    fn sleep_until(&self, deadline: LinkInstant) -> LinkSleep {
        let delay = Duration::from_millis(deadline.as_millis().saturating_sub(self.now_unix_ms()));
        if self.hinted.load(Ordering::SeqCst) && matches!(delay.as_millis(), 1000 | 2000) {
            let _ = self.proxy.send(RetrySleep(delay));
        }
        self.clock.sleep_until(deadline)
    }
}
struct Sent(usize);
struct Listed(bool);
struct Peer {
    clock: Arc<TestClock>,
    arrival: Arrival,
    child: bool,
    created: bool,
    prompts: usize,
    reads: usize,
    after: usize,
    hold: bool,
}
const CHILD: &str = "ses_child";
impl relay_server::Script for Peer {
    fn baseline(&self) -> Option<Value> {
        if self.prompts == 3 && matches!(self.arrival, Arrival::Lost | Arrival::Resumed) {
            return Some(
                json!({"kind":"turnBaseline","openTurnId":(self.arrival==Arrival::Resumed).then_some("three")}),
            );
        }
        None
    }
    fn take_hold(&mut self) -> bool {
        std::mem::take(&mut self.hold)
    }
    fn watch_opened(&mut self, id: u32, relay: &UnixStream) {
        if self.child == self.created {
            assert!(
                self.clock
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
    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        let endpoint =
            json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"});
        let active = if self.created { CHILD } else { SESSION };
        Some(match name {
            "session_read_page" if self.arrival == Arrival::Lost && self.prompts == 3 => {
                let item = json!({"id":"m201","order":"201","firstSeenAtMs":12,"turn":"three","body":{"kind":"assistant","group":{"id":"g201","order":"201"},"body":{"kind":"message","text":{"text":"Answer during the restart","cut":false}}}});
                json!({"kind":"ok","target":args["target"],"page":{"messages":[{"items":[item]}],"asOf":{"kind":"savedHistory","historyId":"book","event":"201"},"pinId":"new","older":{"kind":"exhausted"},"newer":{"kind":"exhausted"}}})
            }
            "session_list" => {
                json!({"sessions":[{"sessionId":active,"machineId":"desktop","title":"Claude test","workspaceId":WORKSPACE,"endpoint":endpoint}]})
            }
            "session_start_options" => {
                json!({"agents":[{"agentProgram":"claude","endpoint":endpoint,"modes":[],"models":[],"catalogue":"none"}],"folders":["/demo"],"foldersTruncated":false})
            }
            "session_create" => {
                self.created = true;
                json!({"status":"created","target":{"endpoint":endpoint,"sessionId":CHILD},"centralSessionId":args["operationId"],"providerEndpoint":endpoint})
            }
            "session_capabilities" => {
                json!({"agentProgram":"claude","state":"loaded","workingDirectory":"/demo","current":{"mode":"auto","model":"default"},"models":[],"modes":[],"skills":[],"commands":[],"attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},"can":{"changeSettings":{"yes":true},"attach":{"no":"agentCannot"},"findFiles":{"yes":true},"fork":{"yes":true},"compact":{"yes":true}}})
            }
            "session_command_submit" => {
                self.prompts += 1;
                assert_eq!(args["target"]["sessionId"], active);
                assert_eq!(
                    args["request"]["action"]["parts"][0]["text"],
                    self.prompts.to_string()
                );
                assert!(self.clock.proxy.send(Sent(self.prompts)).is_ok());
                json!({"commandId":args["request"]["requestId"],"outcome":{"kind":"onRecord","receipt":self.prompts}})
            }
            "approval_decide" if self.arrival == Arrival::Typed => {
                panic!("typing authorized a command")
            }
            "approval_decide" if matches!(self.arrival, Arrival::Decision | Arrival::Settled) => {
                assert_eq!(args["target"]["sessionId"], active);
                assert_eq!(args["requestId"], "r");
                assert_eq!(args["answer"], json!({"kind":"approval","optionId":1}));
                assert_eq!(
                    self.after,
                    if self.arrival == Arrival::Decision {
                        3
                    } else {
                        1
                    }
                );
                assert!(self.clock.proxy.send(Decided).is_ok());
                json!({"kind":"savedDecision"})
            }
            "session_approvals_list" => {
                if self.child != self.created {
                    return Some(json!({"status":"ready","items":[]}));
                }
                assert_eq!(args["target"]["sessionId"], active);
                self.reads += 1;
                let hinted = self.clock.hinted.load(Ordering::SeqCst);
                if hinted {
                    self.after += 1;
                }
                eprintln!(
                    "list {active} after hint={} at {}",
                    self.after,
                    self.clock.now_unix_ms()
                );
                // Central stops answering once the known request is cached.
                self.hold = hinted
                    && ((matches!(
                        self.arrival,
                        Arrival::Joining
                            | Arrival::LostRead
                            | Arrival::SlowTyping
                            | Arrival::LoadingTyping
                    ) && self.after == 1)
                        || (self.arrival == Arrival::Current && self.after > 1)
                        || (self.arrival == Arrival::Decision && self.after == 3));
                let _ = self.clock.proxy.send(Listed(self.hold));
                if self.arrival == Arrival::Empty
                    || (self.arrival == Arrival::Elsewhere && self.after > 1)
                {
                    json!({"status":"ready","items":[]})
                } else if hinted
                    && (self.arrival == Arrival::Unavailable
                        || self.arrival == Arrival::FailedOnce && self.after == 1)
                {
                    json!({"status":"unavailable","reason":"Central away"})
                } else if hinted && self.arrival == Arrival::Pair {
                    let mut items = Vec::new();
                    for (at, id, title) in [(100, "one", "Read guide"), (3100, "two", "Read plan")]
                    {
                        if self.clock.now_unix_ms() >= at {
                            items.push(json!({"kind":"providerApproval","requestId":id,"title":title,"options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]}));
                        }
                    }
                    json!({"status":"ready","items":items})
                } else if hinted
                    && (!matches!(self.arrival, Arrival::Delayed | Arrival::FailedOnce)
                        || self.clock.now_unix_ms() >= 1000)
                {
                    let subject = (self.arrival == Arrival::Decision).then(|| {
                        (1..=60)
                            .map(|n| format!("guide row {n}\n"))
                            .collect::<String>()
                    });
                    json!({"status":"ready","items":[{"kind":"providerApproval","requestId":"r","title":"Read guide","subject":subject,"options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]}]})
                } else {
                    json!({"status":"ready","items":[]})
                }
            }
            _ => return None,
        })
    }
}
fn send_turn(follow: &mut Follow, turn: &str, activity: &str) {
    follow.send(json!({"kind":"turnActivity","activity":activity,"turnId":turn}));
}

fn exercise(child: bool, arrival: Arrival) {
    crate::shell_schedule::one_worker!();
    let app = App::headless(Default::default()).unwrap();
    crate::shell_schedule::schedule_ui(&app);
    let clock = Arc::new(TestClock {
        clock: ManualLinkClock::new(),
        proxy: app.proxy(),
        hinted: AtomicBool::new(false),
    });
    let (ui, relay) = UnixStream::pair().unwrap();
    let mut peer = Peer {
        clock: clock.clone(),
        arrival,
        child,
        created: false,
        prompts: 0,
        reads: 0,
        after: 0,
        hold: false,
    };
    let server = std::thread::spawn(move || {
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut peer));
        peer
    });
    let subscribed = Rc::new(RefCell::new(None));
    let stream = subscribed.clone();
    app.on_message(move |cx, follow: &Follow| {
        stream.replace(Some(Follow {
            id: follow.id,
            relay: follow.relay.try_clone().unwrap(),
            sequence: 1,
        }));
        cx.app().request_redraw();
    });
    let sent = Rc::new(Cell::new(0));
    let count = sent.clone();
    app.on_message(move |cx, prompts: &Sent| {
        count.set(prompts.0);
        cx.app().request_redraw();
    });
    let listed = Rc::new(Cell::new(false));
    let ready = listed.clone();
    let stalled = Rc::new(Cell::new(false));
    let held = stalled.clone();
    app.on_message(move |cx, status: &Listed| {
        held.set(status.0);
        ready.set(true);
        cx.app().request_redraw();
    });
    let advance = clock.clone();
    let signals = subscribed.clone();
    app.on_message(move |_, sleep: &RetrySleep| {
        // Observe the manual failure before the first automatic retry is due.
        // The outage journeys advance through backoff and recovery.
        if arrival == Arrival::Unavailable {
            assert_eq!(advance.now_unix_ms(), 0);
            assert_eq!(sleep.0, Duration::from_secs(1));
        } else if arrival == Arrival::Pair && advance.now_unix_ms() == 0 {
            advance.clock.advance(Duration::from_millis(100));
            signals
                .borrow_mut()
                .as_mut()
                .unwrap()
                .send(json!({"kind":"approvalsChanged"}));
        } else if arrival == Arrival::Pair || sleep.0 == Duration::from_secs(1) {
            advance.clock.advance(sleep.0);
        }
    });
    let done = Rc::new(Cell::new(false));
    let seen = done.clone();
    let answered = done.clone();
    app.on_message(move |cx, _: &Decided| {
        if arrival != Arrival::Settled {
            answered.set(true);
            cx.quit();
        }
    });
    let result = run_with_stream(
        app,
        ui,
        CliOptions {
            machine: None,
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
        },
        clock.clone(),
        None,
        |tui| {
            let weak = tui.weak();
            let mut phase = 0;
            let mut page = Vec::new();
            let expected = if arrival == Arrival::Unavailable {
                "Approvals unavailable"
            } else {
                "Read guide"
            };
            tui.app.on_headless_frame(move |cx, frame| {
                let tui = weak.upgrade().unwrap();
                let raw = (0..frame.height).map(|y| frame.row(y)).collect::<Vec<_>>().join("\n");
                let mut stream = subscribed.borrow_mut();
                let ready = !raw.contains("esc interrupt") && !raw.contains("Ready");
                let opened = raw.contains("Native transcript");
                let running = raw.contains("esc interrupt");
                let home = matches!(&*tui.route(), opencode_tui::Route::Home);
                if phase >= 10 && !matches!(arrival,Arrival::Empty|Arrival::Settled|Arrival::Elsewhere) {
                    assert!(!raw.contains("No waiting requests"), "{raw}");
                    if arrival == Arrival::Current {
                        assert!(!raw.contains("Loading approvals") && !raw.contains("Refreshing approvals"), "{raw}");
                    }
                }
                let keys: &[&str] = match phase {
                    0 if raw.contains("Claude test") => &["enter"],
                    1 if child && opened && raw.contains("Claude") => &["/", "n", "e", "w", "enter"],
                    1 if !child && opened && listed.get() => {
                        phase = 2;
                        &["1", "enter"]
                    }
                    2 if home && raw.contains("Claude · Auto") => &["1", "enter"],
                    3 if sent.get() == 1 && listed.get() && opened && ready && stream.is_some() => {
                        if child {
                            assert!(matches!(&*tui.route(), opencode_tui::Route::Session { id } if id.as_str() == CHILD));
                        }
                        &["2", "enter"]
                    }
                    4 if sent.get() == 2 && ready => {
                        send_turn(stream.as_mut().unwrap(), "two", "running");
                        &[]
                    }
                    5 if running => {
                        send_turn(stream.as_mut().unwrap(), "two", "ended");
                        &[]
                    }
                    6 if ready => &["3", "enter"],
                    7 if sent.get() == 3 => {
                        send_turn(stream.as_mut().unwrap(), "three", "running");
                        &[]
                    }
                    8 if matches!(arrival,Arrival::Lost|Arrival::Resumed) && running=>{
                        &["d","r","a","f","t"]
                    }
                    9 if matches!(arrival,Arrival::Lost|Arrival::Resumed) && raw.contains("draft")=>{
                        stream.as_mut().unwrap().lose_link();
                        &[]
                    }
                    10 if matches!(arrival,Arrival::Lost|Arrival::Resumed) && !raw.contains("Refresh · Reconnect") && raw.contains("Connection lost.")=>{
                        assert!(raw.contains("Coming back by itself."),"{raw}");
                        assert!(raw.contains("draft"),"{raw}");
                        for stale in ["Session failed","The live link","Ready","Running","Interrupt turn"]{
                            assert!(!raw.contains(stale),"{raw}");
                        }
                        println!("mid-turn loss {raw}");
                        if arrival==Arrival::Lost{clock.clock.advance(Duration::from_secs(1));&[]}else{&["tap:Connection lost"]}
                    }
                    11 if matches!(arrival,Arrival::Lost|Arrival::Resumed) && !raw.contains("Connection lost") && raw.contains("draft")
                        && (arrival==Arrival::Lost && ready && raw.contains("Answer during the restart") || arrival==Arrival::Resumed && running && !raw.contains("Interrupt turn"))=>{
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    8 if running => {
                        assert!(!raw.contains("asks:"));
                        clock.hinted.store(true, Ordering::SeqCst);
                        if matches!(arrival, Arrival::Manual | Arrival::Unavailable|Arrival::Empty) {
                            phase = 9;
                            &["/","a","p","p","r","o","v","a","l","s","enter"]
                        } else {
                            let hint = json!({"kind":"approvalsChanged"});
                            stream.as_mut().unwrap().send(hint);
                            &[]
                        }
                    }
                    9 if matches!(arrival,Arrival::Joining|Arrival::LostRead|Arrival::SlowTyping|Arrival::LoadingTyping) && stalled.get() => &["/","a","p","p","r","o","v","a","l","s","enter"],
                    10 if arrival==Arrival::LoadingTyping && raw.contains("Refreshing approvals")=>&["d","o","space","a"],
                    11 if arrival==Arrival::SlowTyping && raw.contains("Trying again.")=>&["d","o","space","a"],
                    11|12 if matches!(arrival,Arrival::LoadingTyping|Arrival::SlowTyping) && !tui.dialogs.is_open() && tui.textarea.borrow().as_ref().is_some_and(|area|area.text()=="do a")=>{
                        assert_eq!(sent.get(),3);
                        seen.set(true);cx.quit();return;
                    }
                    10 if matches!(arrival,Arrival::Joining|Arrival::LostRead|Arrival::SlowTyping) && raw.contains("Refreshing approvals") => {
                        assert_eq!(clock.now_unix_ms(), 0);
                        clock.clock.advance(Duration::from_secs(10));
                        &[]
                    }
                    11 if arrival==Arrival::LostRead && raw.contains("Trying again.")=>{
                        assert_eq!(clock.now_unix_ms(),10_000);
                        stream.as_mut().unwrap().lose_link();
                        &[]
                    }
                    11 if arrival==Arrival::Joining && raw.contains("Trying again.") && raw.contains("10 seconds")=>{
                        assert!(!raw.contains("Loading approvals"),"{raw}");
                        clock.clock.advance(Duration::from_secs(55)); &[]
                    }
                    9 if raw.contains("asks:") => &["tap:asks:"],
                    10 if arrival == Arrival::Pair && raw.contains("Approval 1/2") => {
                        assert!(raw.contains("Read guide"), "{raw}");
                        assert_eq!(clock.now_unix_ms(), 3100);
                        println!("First request {raw}");
                        &["tap:Next"]
                    }
                    11 if arrival == Arrival::Pair && raw.contains("Approval 2/2") => {
                        assert!(raw.contains("Read plan"), "{raw}");
                        println!("Second request {raw}");
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    10 if arrival == Arrival::Decision && raw.contains(expected) => {
                        assert!(!raw.contains("guide row 60"));
                        &["end"]
                    }
                    11 if arrival == Arrival::Decision && raw.contains("guide row 60") => {
                        page = raw.lines().filter(|row| row.contains("guide row"))
                            .map(str::to_owned).collect();
                        stream.as_mut().unwrap().send(json!({"kind":"approvalsChanged"}));
                        &[]
                    }
                    12 if arrival == Arrival::Decision && stalled.get() => {
                        let during: Vec<_> = raw.lines().filter(|row| row.contains("guide row")).collect();
                        assert_eq!(during, page);
                        assert_eq!(clock.now_unix_ms(), 1000);
                        clock.clock.advance(Duration::from_millis(700));
                        println!("Held repeat at decision {raw}");
                        &["down","enter"]
                    }
                    10 if arrival==Arrival::Typed && raw.contains("Read guide")=>{
                        clock.clock.advance(Duration::from_millis(700));
                        &["repeat:down", "enter"]
                    }
                    11 if arrival==Arrival::Typed && raw.contains("Choose first")=> &["down","repeat:enter","p","l","e","a","s","e","space","paste"],
                    12 if arrival==Arrival::Typed && !tui.dialogs.is_open() && raw.contains("please make it quick")=>{
                        assert_eq!(tui.textarea.borrow().as_ref().unwrap().text(),"please make it quick");
                        seen.set(true);cx.quit();return;
                    }
                    10 if arrival==Arrival::Empty && raw.contains("No waiting requests")=> &["z"],
                    10 if arrival==Arrival::Settled && raw.contains("Read guide")=> {clock.clock.advance(Duration::from_millis(700));&["down","enter"]},
                    10 if arrival==Arrival::Elsewhere && raw.contains("Read guide")=>{
                        stream.as_mut().unwrap().send(json!({"kind":"approvalsChanged"})); &[]
                    }
                    11 if matches!(arrival,Arrival::Settled|Arrival::Elsewhere) && !tui.dialogs.is_open()=> &["z"],
                    11|12 if matches!(arrival,Arrival::Empty|Arrival::Settled|Arrival::Elsewhere) && !tui.dialogs.is_open() && tui.textarea.borrow().as_ref().is_some_and(|a|a.text()=="z")=>{
                        seen.set(true);cx.quit();return
                    }
                    10..=12 if !matches!(arrival, Arrival::Typed | Arrival::Pair | Arrival::Decision|Arrival::Settled|Arrival::Elsewhere|Arrival::Empty)
                        && raw.contains(expected) => {
                        println!("{arrival:?} child={child} {raw}");
                        seen.set(true);
                        cx.quit();
                        return;
                    }
                    _ => return,
                };
                eprintln!("phase {phase}");
                phase += 1;
                cx.app().defer(move |cx| {
                    for key in keys {
                        if let Some(word)=key.strip_prefix("tap:"){crate::shell_schedule::tap_word(cx.app(),word);continue;}
                        if *key == "paste" {cx.app().dispatch(Event::Paste("make it quick".into()));continue;}
                        let mut event = KeyEvent::from_shortcut(key.trim_start_matches("repeat:")).unwrap();
                        if key.starts_with("repeat:") {event.kind=opentui::input::KeyEventKind::Repeat;}
                        cx.app().dispatch(Event::Key(event));
                    }
                });
            });
            let _watchdog = tui.app.set_timeout(Duration::from_secs(5), |cx| {
                let frame = cx.app().capture().unwrap();
                for y in 0..frame.height {
                    eprintln!("{}", frame.row(y));
                }
                cx.quit();
            });
        },
    );
    assert_eq!(result, Ok(()));
    let peer = server.join().unwrap();
    assert!(
        done.get(),
        "{arrival:?} child={child} reads={} after={} prompts={}",
        peer.reads,
        peer.after,
        peer.prompts
    );
    assert_eq!(peer.prompts, 3);
    assert_eq!(
        peer.after,
        match arrival {
            Arrival::Lost | Arrival::Resumed => 0,
            Arrival::Empty | Arrival::Settled | Arrival::SlowTyping | Arrival::LoadingTyping => 1,
            Arrival::Elsewhere => 2,
            Arrival::Pair => 4,
            Arrival::Decision => 3,
            Arrival::Delayed | Arrival::FailedOnce | Arrival::Joining | Arrival::LostRead => 2,
            Arrival::Typed | Arrival::Current | Arrival::Manual | Arrival::Unavailable => 1,
        }
    );
}
#[test]
fn new_session_receives_a_hint_after_another_turn() {
    exercise(true, Arrival::Current);
}
#[test]
fn opened_session_receives_the_delayed_request() {
    exercise(false, Arrival::Delayed);
}
#[test]
fn new_session_receives_the_delayed_request() {
    exercise(true, Arrival::Delayed);
}
#[test]
fn failed_first_read_gets_the_delayed_request() {
    exercise(true, Arrival::FailedOnce);
}
#[test]
fn manual_requests_reads_the_new_session() {
    exercise(true, Arrival::Manual);
}
#[test]
fn manual_requests_does_not_call_an_unavailable_list_empty() {
    exercise(true, Arrival::Unavailable);
}

#[test]
fn requests_joins_the_stalled_hint_and_the_dialog_recovers_on_retry() {
    exercise(true, Arrival::Joining);
}

#[test]
fn decision_at_the_end_of_a_long_request_reaches_central_during_a_repeat() {
    exercise(true, Arrival::Decision);
}

#[test]
fn both_requests_are_readable_after_two_hints_a_hundred_ms_apart() {
    exercise(true, Arrival::Pair);
}

#[test]
fn a_lost_link_has_one_notice_and_keeps_the_draft_mid_turn() {
    exercise(true, Arrival::Lost);
}

#[test]
fn reconnect_recovers_the_open_turn_and_its_controls() {
    exercise(false, Arrival::Resumed)
}
#[test]
fn empty_approval_dialog_forwards_the_first_character() {
    exercise(false, Arrival::Empty)
}
#[test]
fn last_decision_returns_typing_to_the_composer() {
    exercise(false, Arrival::Settled)
}
#[test]
fn an_external_decision_returns_typing_to_the_composer() {
    exercise(false, Arrival::Elsewhere)
}
#[test]
fn follow_closing_while_requests_waits_restarts_the_list_after_the_ten_second_notice() {
    exercise(false, Arrival::LostRead)
}

#[test]
fn prose_during_an_approval_read_goes_to_the_composer() {
    exercise(false, Arrival::LoadingTyping)
}
#[test]
fn prose_during_the_slow_notice_goes_to_the_composer() {
    exercise(false, Arrival::SlowTyping)
}

#[test]
fn typing_and_key_repeat_never_decide_a_displayed_request() {
    exercise(false, Arrival::Typed)
}
