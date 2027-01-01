//! Warm-cache launch catch-up, start-by-name freshness, and explicit failure notices
//! with an offered session list over the real FD 3 relay and headless native shell.
use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_query};
use opencode_tui::Route;
use opentui::input::{Event, KeyEvent};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
};

const MAC_A: &str = "01938a3e-7c2d-7a11-8b22-3344556677a1";
const MAC_B: &str = "01938a3e-7c2d-7a11-8b22-3344556677b2";
const NEW_SESSION: &str = "00000000-0000-7000-8000-000000000333";
const MISSING_SESSION: &str = "00000000-0000-7000-8000-000000000444";

fn endpoint() -> Value {
    json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"})
}

fn row(id: &str, machine: &str, title: &str) -> Value {
    json!({
        "sessionId": id, "machineId": machine, "title": title,
        "workspaceId": WORKSPACE, "endpoint": endpoint(),
    })
}

fn machines() -> Value {
    json!([
        {"machineId": MAC_A, "label": "studio-mac.local", "thisMac": true, "reachable": true, "endpoints": [endpoint()]},
        {"machineId": MAC_B, "label": "remote-mac.local", "thisMac": false, "reachable": true, "endpoints": [endpoint()]}
    ])
}

fn opts(session: Option<&str>, machine: Option<&str>) -> CliOptions {
    CliOptions {
        session: session.map(|id| id.parse().unwrap()),
        workspace: Some(WORKSPACE.parse().unwrap()),
        machine: machine.map(|id| id.parse().unwrap()),
    }
}

fn flat(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace("- ", "-")
}

fn press_key(app: &opentui::app::App, key: &'static str) {
    app.defer(move |cx| {
        cx.app()
            .dispatch(Event::Key(KeyEvent::from_shortcut(key).unwrap()))
    });
}

struct LaunchScript {
    cached_sessions: Vec<Value>,
    catchup_sessions: Vec<Value>,
    followup_sessions: Option<Vec<Value>>,
    fail_list: Arc<AtomicBool>,
    fail_cached_only: bool,
    fail_catchup: bool,
    catchup_partial: bool,
    catchup_calls: usize,
    focus_error: Option<Value>,
    reads: Vec<Value>,
    focused: Vec<String>,
}

impl LaunchScript {
    fn warm_complete(cached_sessions: Vec<Value>, catchup_sessions: Vec<Value>) -> Self {
        Self {
            cached_sessions,
            catchup_sessions,
            followup_sessions: None,
            fail_list: Arc::new(AtomicBool::new(false)),
            fail_cached_only: false,
            fail_catchup: false,
            catchup_partial: false,
            catchup_calls: 0,
            focus_error: None,
            reads: Vec::new(),
            focused: Vec::new(),
        }
    }
}

impl relay_server::Script for LaunchScript {
    fn take_hold(&mut self) -> bool {
        false
    }

    fn reply(&mut self, name: &str, args: &Value) -> Option<Value> {
        match name {
            "session_list" => {
                let mode = args["directoryRead"].clone();
                self.reads.push(mode.clone());
                if self.fail_list.load(SeqCst)
                    || (self.fail_cached_only && mode == "cached")
                    || (self.fail_catchup && mode == "catchup")
                {
                    return Some(json!({
                        "mcpResult": "error", "kind": "unavailable",
                        "message": "Central could not be reached"
                    }));
                }
                let (sessions, partial) = if mode == "catchup" {
                    self.catchup_calls += 1;
                    if self.catchup_calls == 1 {
                        (self.catchup_sessions.clone(), self.catchup_partial)
                    } else {
                        (
                            self.followup_sessions
                                .clone()
                                .unwrap_or_else(|| self.catchup_sessions.clone()),
                            false,
                        )
                    }
                } else {
                    (self.cached_sessions.clone(), false)
                };
                Some(json!({"partial": partial, "machines": machines(), "sessions": sessions}))
            }
            "session_focus" => {
                if let Some(session_id) = args["target"]["sessionId"].as_str() {
                    self.focused.push(session_id.to_owned());
                }
                self.focus_error.clone()
            }
            _ => None,
        }
    }
}

fn drive_launch(
    script: LaunchScript,
    options: CliOptions,
    query: Option<String>,
    mut check: impl FnMut(&opencode_tui::Tui, &str) -> bool + 'static,
) -> (Vec<Value>, Vec<String>) {
    crate::shell_schedule::one_worker!();
    let app = crate::shell_schedule::default_app();
    let (ui, relay) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || {
        let mut script = script;
        relay_server::serve_requests(relay, Arc::default(), false, None, Some(&mut script));
        (script.reads, script.focused)
    });
    let observed = Rc::new(Cell::new(false));
    let seen = observed.clone();
    let result = run_with_query(
        app,
        ui,
        options,
        query,
        Arc::new(ManualLinkClock::new()),
        None,
        move |tui| {
            let weak = tui.weak();
            let mut frames = 0;
            tui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                frames += 1;
                assert!(
                    frames < 300,
                    "timed out waiting for expected frame:\n{text}"
                );
                if check(&ui, &text) {
                    seen.set(true);
                    cx.quit();
                    return;
                }
                cx.app().request_redraw();
            });
        },
    );
    assert_eq!(result, Ok(()));
    let outcome = server.join().unwrap();
    assert!(
        observed.get(),
        "headless frame never reached expected state"
    );
    outcome
}

#[test]
fn warm_complete_cache_catches_up_on_new_id_and_skips_catchup_on_cached_id() {
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Brand New External"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    let (reads, focused) = drive_launch(
        script,
        opts(Some(NEW_SESSION), None),
        None,
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == NEW_SESSION),
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert_eq!(focused, [NEW_SESSION]);

    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    let (reads, focused) = drive_launch(
        script,
        opts(Some(SESSION), None),
        None,
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == SESSION),
    );
    assert_eq!(
        reads,
        ["cached"],
        "cached-id launch must make 0 catchup calls"
    );
    assert_eq!(focused, [SESSION]);
}

#[test]
fn warm_complete_cache_start_by_name_catches_up_for_new_and_ambiguous_matches() {
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "External Hotfix"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    let (reads, focused) = drive_launch(
        script,
        opts(None, None),
        Some("External".into()),
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == NEW_SESSION),
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert_eq!(focused, [NEW_SESSION]);

    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Fresh Lead"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    let (reads, focused) =
        drive_launch(script, opts(None, None), Some("Lead".into()), |ui, text| {
            if !text.contains("Daily Lead") || !text.contains("Fresh Lead") {
                return false;
            }
            assert!(ui.dialogs.is_open() && matches!(&*ui.route(), Route::Home));
            true
        });
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(
        focused.is_empty(),
        "ambiguous start-by-name must never focus"
    );
}

#[test]
fn missing_id_and_wrong_machine_render_notice_and_offer_session_list() {
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    let (reads, focused) = drive_launch(
        script,
        opts(Some(MISSING_SESSION), None),
        None,
        |ui, text| {
            let flat = flat(text);
            if !flat.contains("was not found") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(&format!(
                    "Session {MISSING_SESSION} was not found on studio-mac, remote-mac."
                )),
                "{text}"
            );
            assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());

    let script = LaunchScript::warm_complete(
        vec![
            row(SESSION, MAC_A, "Daily Lead"),
            row(NEW_SESSION, MAC_B, "Remote Thread"),
        ],
        vec![
            row(SESSION, MAC_A, "Daily Lead"),
            row(NEW_SESSION, MAC_B, "Remote Thread"),
        ],
    );
    let (reads, focused) = drive_launch(
        script,
        opts(Some(NEW_SESSION), Some(MAC_A)),
        None,
        |ui, text| {
            let flat = flat(text);
            if !flat.contains("was not found") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(&format!(
                    "Session {NEW_SESSION} was not found on studio-mac; it is on remote-mac."
                )),
                "{text}"
            );
            assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());
}

#[test]
fn failed_open_and_failed_initial_list_render_real_reason_with_picker() {
    let mut script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    script.focus_error = Some(json!({
        "mcpResult": "error", "kind": "unavailable", "message": "Router unreachable"
    }));
    let (reads, focused) = drive_launch(script, opts(Some(SESSION), None), None, |ui, text| {
        let flat = flat(text);
        if !flat.contains("Could not open session") || !flat.contains("Daily Lead") {
            return false;
        }
        assert!(
            flat.contains(SESSION) && flat.contains("Router unreachable"),
            "{text}"
        );
        assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
        assert!(matches!(&*ui.route(), Route::Home));
        true
    });
    assert_eq!(reads, ["cached"]);
    assert_eq!(focused, [SESSION]);

    for (session, query, needle) in [
        (Some(SESSION), None, SESSION),
        (None, Some("Daily".into()), "Daily"),
    ] {
        let script = LaunchScript::warm_complete(vec![], vec![]);
        script.fail_list.store(true, SeqCst);
        let (reads, focused) = drive_launch(script, opts(session, None), query, move |ui, text| {
            let flat = flat(text);
            if !flat.contains("Could not load sessions") {
                return false;
            }
            assert!(flat.contains(needle), "{text}");
            assert!(
                flat.contains(agstui_opencode_transport::REQUEST_FAILED),
                "{text}"
            );
            assert!(flat.contains("Press r to retry"), "{text}");
            assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        });
        assert_eq!(reads, ["cached", "awaitInitial"]);
        assert!(focused.is_empty());
    }
}

#[test]
fn failed_catchup_during_launch_shows_incomplete_notice_instead_of_false_missing() {
    let mut script = LaunchScript::warm_complete(vec![row(SESSION, MAC_A, "Daily Lead")], vec![]);
    script.fail_catchup = true;
    let (reads, focused) = drive_launch(
        script,
        opts(Some(MISSING_SESSION), None),
        None,
        |ui, text| {
            let flat = flat(text);
            if !flat.contains("Could not finish loading sessions") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
            flat.contains(&format!(
                "Could not finish loading sessions on studio-mac, remote-mac to find {MISSING_SESSION}. Choose from the list, or reopen Sessions to refresh."
            )),
            "{text}"
        );
            assert!(!flat.contains("was not found"), "{text}");
            assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());

    let mut script = LaunchScript::warm_complete(vec![row(SESSION, MAC_A, "Daily Lead")], vec![]);
    script.fail_catchup = true;
    let (reads, focused) = drive_launch(
        script,
        opts(None, None),
        Some("nonexistent".into()),
        |ui, text| {
            let flat = flat(text);
            if !flat.contains("Could not finish loading sessions") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(
                    "Could not finish loading sessions on studio-mac, remote-mac to find \"nonexistent\". Choose from the list, or reopen Sessions to refresh."
                ),
                "{text}"
            );
            assert!(!flat.contains("No matching session found"), "{text}");
            assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());
}

#[test]
fn stale_name_match_shows_freshness_warning_when_catchup_fails() {
    let mut script = LaunchScript::warm_complete(
        vec![
            row(SESSION, MAC_A, "Daily Lead"),
            row(NEW_SESSION, MAC_B, "Other Chat"),
        ],
        vec![],
    );
    script.fail_catchup = true;
    let (reads, focused) = drive_launch(
        script,
        opts(None, None),
        Some("Daily Lead".into()),
        |ui, text| {
            let flat = flat(text);
            if !flat.contains("Showing cached matches.") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(
                    "Could not finish loading sessions on studio-mac, remote-mac to check for newer matches for \"Daily Lead\". Showing cached matches."
                ),
                "{text}"
            );
            assert!(!flat.contains("Other Chat"), "{text}");
            assert!(ui.dialogs.is_open() && ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(
        focused.is_empty(),
        "stale cached match must not open when catch-up fails"
    );
}

#[path = "launch_recovery_test.rs"]
mod launch_recovery;
