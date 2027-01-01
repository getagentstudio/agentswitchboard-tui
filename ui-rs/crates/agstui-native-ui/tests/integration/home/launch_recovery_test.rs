use super::*;

#[test]
fn truncated_catchup_reply_does_not_claim_not_found_or_open_stale_name_match_and_next_read_stays_catchup()
 {
    // Case A: --session <missing-from-page-1> with truncated catch-up (Ok, partial=true) carrying a Page-1 row.
    let mut script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Page One Chat"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    script.catchup_partial = true;
    script.followup_sessions = Some(vec![
        row(MISSING_SESSION, MAC_B, "Bridged Chat"),
        row(NEW_SESSION, MAC_B, "Page One Chat"),
        row(SESSION, MAC_A, "Daily Lead"),
    ]);
    let mut phase = 0;
    let (reads, focused) = drive_launch(
        script,
        opts(Some(MISSING_SESSION), None),
        None,
        move |ui, text| {
            let flat = flat(text);
            match phase {
                0 if flat.contains("Could not finish loading sessions")
                    && flat.contains("Page One Chat") =>
                {
                    assert!(!flat.contains("was not found"), "{text}");
                    assert!(flat.contains("Daily Lead"), "{text}");
                    assert!(ui.dialogs.is_open() && matches!(&*ui.route(), Route::Home));
                    press_key(&ui.app, "escape");
                }
                1 if !ui.dialogs.is_open() => {
                    let weak = ui.weak();
                    ui.app.defer(move |_| {
                        weak.upgrade()
                            .unwrap()
                            .keymap
                            .dispatch("switchboard.sessions", None);
                    });
                }
                2 if flat.contains("Bridged Chat") => return true,
                _ => return false,
            }
            phase += 1;
            false
        },
    );
    assert_eq!(
        reads,
        ["cached", "catchup", "catchup"],
        "next read must stay catchup"
    );
    assert!(focused.is_empty());

    // Case B: --session <present-on-page-1> with truncated catch-up (Ok, partial=true) -> opens immediately.
    let mut script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Page One Wanted"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    script.catchup_partial = true;
    let (reads, focused) = drive_launch(
        script,
        opts(Some(NEW_SESSION), None),
        None,
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == NEW_SESSION),
    );
    assert_eq!(reads, ["cached", "catchup"]);
    assert_eq!(focused, [NEW_SESSION]);

    // Case C: start-by-name with 1 cached match + truncated catch-up -> warns & does not open; follow-up stays catchup.
    let mut script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![
            row(NEW_SESSION, MAC_B, "Page One Unrelated"),
            row(SESSION, MAC_A, "Daily Lead"),
        ],
    );
    script.catchup_partial = true;
    script.followup_sessions = Some(vec![
        row(MISSING_SESSION, MAC_B, "Second Daily Lead"),
        row(SESSION, MAC_A, "Daily Lead"),
    ]);
    let mut phase = 0;
    let (reads, focused) = drive_launch(
        script,
        opts(None, None),
        Some("Daily Lead".into()),
        move |ui, text| {
            let flat = flat(text);
            match phase {
                0 if flat.contains("Showing cached matches.") && flat.contains("Daily Lead") => {
                    assert!(ui.dialogs.is_open() && matches!(&*ui.route(), Route::Home));
                    press_key(&ui.app, "escape");
                }
                1 if !ui.dialogs.is_open() => {
                    let weak = ui.weak();
                    ui.app.defer(move |_| {
                        weak.upgrade()
                            .unwrap()
                            .keymap
                            .dispatch("switchboard.sessions", None);
                    });
                }
                2 if flat.contains("Second Daily Lead") => return true,
                _ => return false,
            }
            phase += 1;
            false
        },
    );
    assert_eq!(
        reads,
        ["cached", "catchup", "catchup"],
        "next read must stay catchup"
    );
    assert!(
        focused.is_empty(),
        "truncated catch-up must never open stale cached match"
    );
}

#[test]
fn retry_after_failed_initial_load_clears_error_banner() {
    let script = LaunchScript::warm_complete(
        vec![row(SESSION, MAC_A, "Daily Lead")],
        vec![row(SESSION, MAC_A, "Daily Lead")],
    );
    script.fail_list.store(true, SeqCst);
    let fail = script.fail_list.clone();
    let mut phase = 0;
    let (reads, focused) =
        drive_launch(script, opts(Some(SESSION), None), None, move |ui, text| {
            let flat = flat(text);
            match phase {
                0 if flat.contains("Could not load sessions")
                    && flat.contains("Press r to retry") =>
                {
                    fail.store(false, SeqCst);
                    press_key(&ui.app, "r");
                }
                1 if flat.contains("Daily Lead") => {
                    assert!(
                        !flat.contains("Could not load sessions"),
                        "error banner must clear after successful retry:\n{text}"
                    );
                    assert!(
                        ui.toasts.current().is_none(),
                        "error toast must dismiss on retry"
                    );
                    return true;
                }
                _ => return false,
            }
            phase += 1;
            false
        });
    assert_eq!(reads, ["cached", "awaitInitial", "awaitInitial"]);
    assert!(focused.is_empty());
}

#[test]
fn sticky_failed_initial_load_recovers_via_await_initial_for_id_and_name() {
    // Case A: --session <id> when Cached returns sticky startup error, AwaitInitial recovers.
    let mut script = LaunchScript::warm_complete(vec![row(SESSION, MAC_A, "Daily Lead")], vec![]);
    script.fail_cached_only = true;
    let (reads, focused) = drive_launch(
        script,
        opts(Some(SESSION), None),
        None,
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == SESSION),
    );
    assert_eq!(reads, ["cached", "awaitInitial"]);
    assert_eq!(focused, [SESSION]);

    // Case B: start-by-name when Cached returns sticky startup error, AwaitInitial recovers.
    let mut script = LaunchScript::warm_complete(vec![row(SESSION, MAC_A, "Daily Lead")], vec![]);
    script.fail_cached_only = true;
    let (reads, focused) = drive_launch(
        script,
        opts(None, None),
        Some("Daily Lead".into()),
        |ui, _| matches!(&*ui.route(), Route::Session { id } if id.as_str() == SESSION),
    );
    assert_eq!(reads, ["cached", "awaitInitial"]);
    assert_eq!(focused, [SESSION]);
}
