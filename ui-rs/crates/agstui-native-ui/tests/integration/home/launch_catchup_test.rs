//! Warm-cache launch catch-up, start-by-name freshness, and explicit failure notices
//! with an offered session list over the real FD 3 relay and headless native shell.
use super::relay_server::{self, SESSION, WORKSPACE};
use agentstudio_test_support::ManualLinkClock;
use agstui_native_ui::{CliOptions, run_with_query};
use opencode_tui::Route;
use serde_json::{Value, json};
use std::{cell::Cell, os::unix::net::UnixStream, rc::Rc, sync::Arc};

const MAC_A: &str = "01938a3e-7c2d-7a11-8b22-3344556677a1";
const MAC_B: &str = "01938a3e-7c2d-7a11-8b22-3344556677b2";
const NEW_SESSION: &str = "00000000-0000-7000-8000-000000000333";
const MISSING_SESSION: &str = "00000000-0000-7000-8000-000000000444";

fn endpoint() -> Value {
    json!({"endpointId":"claude-local","serviceId":"00000000-0000-0000-0000-000000000001"})
}

fn row(id: &str, machine: &str, title: &str) -> Value {
    json!({
        "sessionId": id,
        "machineId": machine,
        "title": title,
        "workspaceId": WORKSPACE,
        "endpoint": endpoint(),
    })
}

fn machines() -> Value {
    json!([
        {"machineId": MAC_A, "label": "studio-mac.local", "thisMac": true, "reachable": true, "endpoints": [endpoint()]},
        {"machineId": MAC_B, "label": "remote-mac.local", "thisMac": false, "reachable": true, "endpoints": [endpoint()]}
    ])
}

struct LaunchScript {
    cached_sessions: Vec<Value>,
    catchup_sessions: Vec<Value>,
    fail_list: bool,
    fail_catchup: bool,
    focus_error: Option<Value>,
    reads: Vec<Value>,
    focused: Vec<String>,
}

impl LaunchScript {
    fn warm_complete(cached_sessions: Vec<Value>, catchup_sessions: Vec<Value>) -> Self {
        Self {
            cached_sessions,
            catchup_sessions,
            fail_list: false,
            fail_catchup: false,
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
                if self.fail_list || (self.fail_catchup && mode == "catchup") {
                    return Some(json!({
                        "mcpResult": "error",
                        "kind": "unavailable",
                        "message": "Central could not be reached"
                    }));
                }
                let sessions = if mode == "catchup" {
                    self.catchup_sessions.clone()
                } else {
                    self.cached_sessions.clone()
                };
                Some(json!({
                    "partial": false,
                    "machines": machines(),
                    "sessions": sessions,
                }))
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
    check: impl Fn(&opencode_tui::Tui, &str) -> bool + 'static,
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
    // Brand-new external chat absent from warm Complete cache -> 1 catchup call -> opens directly.
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Brand New External"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: Some(NEW_SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        None,
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == NEW_SESSION),
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert_eq!(focused, [NEW_SESSION]);

    // Already-cached ID in warm Complete cache -> 0 catchup calls -> instant direct open.
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: Some(SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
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
    // Case A: brand-new external chat matching "External" absent from stale cache -> opens it.
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "External Hotfix"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        Some("External".into()),
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == NEW_SESSION),
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert_eq!(focused, [NEW_SESSION]);

    // Case B: 1 stale match in cache + 1 newer match on Central -> Choose with both, 0 focus calls.
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Fresh Lead"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        Some("Lead".into()),
        |ui, text| {
            if !text.contains("Daily Lead") || !text.contains("Fresh Lead") {
                return false;
            }
            assert!(ui.dialogs.is_open());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(
        focused.is_empty(),
        "ambiguous start-by-name must never focus"
    );
}

#[test]
fn missing_id_and_wrong_machine_render_notice_and_offer_session_list() {
    // Case A: missing ID across two labeled Macs -> toast names ID & Macs + picker offers list.
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: Some(MISSING_SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        None,
        |ui, text| {
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !flat.contains("was not found") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(&format!(
                    "Session {MISSING_SESSION} was not found on studio-mac, remote-mac."
                )),
                "{text}"
            );
            assert!(ui.dialogs.is_open());
            assert!(ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());

    // Case B: --machine studio-mac --session <id-on-remote-mac> -> catch-up runs, notice names both Macs.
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
        CliOptions {
            session: Some(NEW_SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: Some(MAC_A.parse().unwrap()),
        },
        None,
        |ui, text| {
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !flat.contains("was not found") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(&format!(
                    "Session {NEW_SESSION} was not found on studio-mac; it is on remote-mac."
                )),
                "{text}"
            );
            assert!(ui.dialogs.is_open());
            assert!(ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());
}

#[test]
fn failed_open_and_failed_initial_list_render_real_reason_with_picker() {
    // Case A: session exists in cache, but session_focus fails -> shows real reason + picker list.
    let mut script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    script.focus_error = Some(json!({
        "mcpResult": "error",
        "kind": "unavailable",
        "message": "Router unreachable"
    }));
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: Some(SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        None,
        |ui, text| {
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !flat.contains("Could not open session") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(flat.contains(SESSION), "{text}");
            assert!(flat.contains("Router unreachable"), "{text}");
            assert!(ui.dialogs.is_open());
            assert!(ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached"]);
    assert_eq!(focused, [SESSION]);

    // Case B: initial refresh_sessions fails for --session <id> and for name query -> never silent.
    for (session, query, needle) in [
        (Some(SESSION.parse().unwrap()), None, SESSION),
        (None, Some("Daily".into()), "Daily"),
    ] {
        let mut script = LaunchScript::warm_complete(vec![], vec![]);
        script.fail_list = true;
        let (reads, focused) = drive_launch(
            script,
            CliOptions {
                session,
                workspace: Some(WORKSPACE.parse().unwrap()),
                machine: None,
            },
            query,
            move |ui, text| {
                let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !flat.contains("Could not load sessions") {
                    return false;
                }
                assert!(flat.contains(needle), "{text}");
                assert!(
                    flat.contains(agstui_opencode_transport::REQUEST_FAILED),
                    "{text}"
                );
                assert!(flat.contains("Press r to retry"), "{text}");
                assert!(ui.dialogs.is_open());
                assert!(ui.toasts.current().is_some());
                assert!(matches!(&*ui.route(), Route::Home));
                true
            },
        );
        assert_eq!(reads, ["cached"]);
        assert!(focused.is_empty());
    }
}

#[test]
fn failed_catchup_during_launch_shows_incomplete_notice_instead_of_false_missing() {
    // Missing ID when warm catch-up fails -> must NOT claim "was not found"; must say could not finish loading.
    let mut script = LaunchScript::warm_complete(vec![row(SESSION, MAC_A, "Daily Lead")], vec![]);
    script.fail_catchup = true;
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: Some(MISSING_SESSION.parse().unwrap()),
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        None,
        |ui, text| {
            let flat = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("- ", "-");
            if !flat.contains("Could not finish loading sessions") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(&format!(
                    "Could not finish loading sessions on studio-mac, remote-mac to find {MISSING_SESSION}. Choose from the list or retry."
                )),
                "{text}"
            );
            assert!(!flat.contains("was not found"), "{text}");
            assert!(ui.dialogs.is_open());
            assert!(ui.toasts.current().is_some());
            assert!(matches!(&*ui.route(), Route::Home));
            true
        },
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert!(focused.is_empty());

    // 0-match name query when warm catch-up fails -> must NOT claim "No matching session found".
    let mut script = LaunchScript::warm_complete(vec![row(SESSION, MAC_A, "Daily Lead")], vec![]);
    script.fail_catchup = true;
    let (reads, focused) = drive_launch(
        script,
        CliOptions {
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        Some("nonexistent".into()),
        |ui, text| {
            let flat = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("- ", "-");
            if !flat.contains("Could not finish loading sessions") || !flat.contains("Daily Lead") {
                return false;
            }
            assert!(
                flat.contains(
                    "Could not finish loading sessions on studio-mac, remote-mac to find \"nonexistent\". Choose from the list or retry."
                ),
                "{text}"
            );
            assert!(!flat.contains("No matching session found"), "{text}");
            assert!(ui.dialogs.is_open());
            assert!(ui.toasts.current().is_some());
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
        CliOptions {
            session: None,
            workspace: Some(WORKSPACE.parse().unwrap()),
            machine: None,
        },
        Some("Daily Lead".into()),
        |ui, text| {
            let flat = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("- ", "-");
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
            assert!(ui.dialogs.is_open());
            assert!(ui.toasts.current().is_some());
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
