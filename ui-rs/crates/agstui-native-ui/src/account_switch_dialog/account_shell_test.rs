use super::{FIRST, TabCalls, key, shell, type_text};
use serde_json::{Value, json};

pub(in super::super) fn capabilities(accounts: bool) -> Value {
    let mut caps = json!({
        "agentProgram":"codex", "state":"loaded","current":{},
        "models":[], "modes":[], "skills":[{"name":"echo-tag","description":"Repeat a tag"},{"name":"compact","description":"Compact"}],
        "commands":[{"name":"diff","description":"Compare drafts"},{"name":"auto-mode-setup","description":"Use echo"},{"name":"compact","description":"Compact"}],
        "attachments":{"mediaTypes":[],"maxBytes":0,"maxCount":32,"measured":false},
        "can":{"changeSettings":{"no":"noCatalogue"},"attach":{"no":"agentCannot"},
               "findFiles":{"no":"agentCannot"},"fork":{"yes":true},"compact":{"yes":true}}
    });
    if accounts {
        caps["currentAccountLabel"] = json!("Demo blue");
        caps["accountSwitchSupported"] = json!(true);
    }
    caps
}

pub(in super::super) fn answer(calls: &mut TabCalls, name: &str, args: &Value) -> Value {
    assert_eq!(args["target"]["sessionId"], FIRST);
    let script = &mut calls.account_script;
    if name == "session_account_options" && script.case.is_some() {
        script.reads += 1;
        if script.case == Some(Case::GapFailure) && script.reads == 2 {
            return json!({"kind":"refused"});
        }
        let row = |id: &str| json!({"profileId":id,"label":format!("Demo {id}"),"isCurrent":id=="blue","eligibility":{"kind":"eligible"},"quotaSummary":{"remainingBasisPoints":5000,"stale":false}});
        let view = match script.case {
            Some(Case::Rollback) => pending(),
            Some(Case::Gap | Case::GapFailure | Case::SharedGap) if script.reads == 1 => {
                json!({"kind":"switching","switchId":"switch","targetProfileId":"green","phase":"pendingAtTurnEnd"})
            }
            _ => json!({"kind":"idle"}),
        };
        return json!({"routingMode":"antigravityIsolated","currentProfileId":"blue","currentLabel":"Demo blue","turnActive":true,"turnStalledOnQuota":false,"switchState":view,"accounts":[row("blue"),row("green"),row("red")],"canSwitchInPlace":true,"requiresSingleChatMove":true,"supportedTimings":["atTurnEnd","cancelActiveTurnAndContinue"]});
    }
    if name == "session_account_options" {
        return json!({"routingMode":"proxyV1Affinity","currentProfileId":"blue","currentLabel":"Demo blue","turnActive":false,"turnStalledOnQuota":false,"switchState":{"kind":"idle"},"accounts":[{"profileId":"green","label":"Demo green","isCurrent":false,"eligibility":{"kind":"floorProtected"},"quotaSummary":{"remainingBasisPoints":500,"floorBasisPoints":1000,"stale":false}},{"profileId":"red","label":"Demo red","isCurrent":false,"eligibility":{"kind":"disabled"}}],"canSwitchInPlace":true,"requiresSingleChatMove":false,"supportedTimings":["atTurnEnd","cancelActiveTurnAndContinue"]});
    }
    calls.actions.push(args.clone());
    if script.case == Some(Case::Rollback) {
        return json!({"kind":"accepted","switchId":"switch","phase":"rollingBack","warnings":[]});
    }
    json!({"kind":"switched","switchId":"switch","fromProfileId":"blue","toProfileId":"green","toLabel":"Demo green","warnings":[{"kind":"belowWeeklyFloor","remainingBasisPoints":500,"floorBasisPoints":1000}]})
}

#[test]
fn slash_account_confirms_a_floor_override_through_fd3() {
    shell(
        TabCalls {
            accounts: true,
            no_approvals: true,
            ..Default::default()
        },
        |ui, _, calls, _| {
            let weak = ui.weak();
            let mut phase = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                match phase {
                    0 if text.contains("Account: Demo blue") && ui.local.catalog_ready() => {
                        assert!(
                            ui.keymap
                                .commands()
                                .iter()
                                .any(|c| c.id == "switchboard.account"
                                    && c.slash.as_ref().is_some_and(|s| s.name == "account"))
                        );
                        phase = 1;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "/account");
                            key(cx.app(), "enter");
                        });
                    }
                    1 if text.contains("Demo green") && text.contains("Below floor") => {
                        assert!(
                            text.contains("Demo red") && text.contains("Disabled"),
                            "{text}"
                        );
                        phase = 2;
                        cx.app().defer(|cx| key(cx.app(), "enter"));
                    }
                    2 if text.contains("Switch Anyway")
                        && text.contains("at or below the weekly floor") =>
                    {
                        assert!(calls.lock().unwrap().actions.is_empty());
                        phase = 3;
                        cx.app().defer(|cx| key(cx.app(), "enter"));
                    }
                    3 if !ui.dialogs.is_open() && text.contains("Account switched") => {
                        let peer = calls.lock().unwrap();
                        assert_eq!(peer.actions.len(), 1);
                        assert_eq!(peer.actions[0]["targetProfileId"], "green");
                        assert_eq!(peer.actions[0]["timing"], "atTurnEnd");
                        assert_eq!(
                            uuid::Uuid::parse_str(peer.actions[0]["requestId"].as_str().unwrap())
                                .unwrap()
                                .get_version_num(),
                            7
                        );
                        cx.quit();
                    }
                    _ => {}
                }
            });
        },
    );
}

#[derive(Debug, Default)]
pub(crate) struct Script {
    case: Option<Case>,
    pub(crate) event: Option<Value>,
    reads: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Case {
    Timing,
    Marker,
    Rollback,
    Cursor,
    Gap,
    GapFailure,
    SharedGap,
}

fn pending() -> Value {
    json!({"kind":"rollbackPending","switchId":"switch","requestId":"01938a3e-7c2d-7a11-8b22-334455667743","fromProfileId":"blue","toProfileId":"green","timing":"atTurnEnd","reason":"busy"})
}
fn account_event(case: Case, sequence: u64) -> Value {
    let view = if case == Case::SharedGap {
        json!({"kind":"switching","switchId":"switch","targetProfileId":"green","phase":"pendingAtTurnEnd"})
    } else if case == Case::Rollback {
        pending()
    } else {
        json!({"kind":"idle"})
    };
    json!({"phase":"live","cursor":{"epoch":"9","sequence":sequence.to_string()},"record":{"sequence":sequence,"event":{"kind":"accountStateChanged","payload":{"currentProfileId":"blue","currentLabel":"Demo blue","switchState":view}}}})
}
#[test]
fn account_timing_toggles_twice_without_switching() {
    exercise(Case::Timing)
}
#[test]
fn account_only_current_row_is_marked() {
    exercise(Case::Marker)
}
#[test]
fn account_identical_rollback_restores_retry() {
    exercise(Case::Rollback)
}
#[test]
fn account_cursor_survives_renewal() {
    exercise(Case::Cursor)
}
#[test]
fn account_progress_reconciles_after_renewal() {
    exercise(Case::Gap)
}

#[test]
fn account_gap_failure_reports_unknown() {
    exercise(Case::GapFailure)
}
fn exercise(case: Case) {
    shell(
        TabCalls {
            accounts: true,
            no_approvals: true,
            account_script: Script {
                case: Some(case),
                ..Default::default()
            },
            ..Default::default()
        },
        move |ui, source, calls, clock| {
            let weak = ui.weak();
            let mut phase = 0;
            let mut revision = 0;
            ui.app.on_headless_frame(move |cx, frame| {
                let ui = weak.upgrade().unwrap();
                let text = frame.text();
                let on = |name: &str| {
                    text.lines().any(|line| {
                        line.contains('┃') && line.contains(name) && line.contains("Eligible")
                    })
                };
                let trigger = |event| {
                    let mut peer = calls.lock().unwrap();
                    if let Some(sequence) = event {
                        peer.account_script.event = Some(account_event(case, sequence));
                    } else {
                        clock.advance(std::time::Duration::from_secs(270));
                        peer.renewal.end = Some("stop");
                    }
                    drop(peer);
                    let client = source.clone();
                    cx.app().spawn(
                        async move {
                            client.refresh_sessions().await;
                        },
                        |_, ()| {},
                    );
                };
                let sent = calls.lock().unwrap().actions.clone();
                match phase {
                    0 if text.contains("Account: Demo blue")
                        && ui.local.catalog_ready()
                        && source.connection().live() =>
                    {
                        if matches!(case, Case::Cursor | Case::Rollback | Case::SharedGap) {
                            trigger(Some(2));
                        }
                        phase = 1;
                    }
                    1 if !matches!(case, Case::Cursor | Case::Rollback | Case::SharedGap)
                        || source
                            .account_event(FIRST)
                            .is_some_and(|p| p.current_profile_id.is_some()) =>
                    {
                        phase = 2;
                        cx.app().defer(|cx| {
                            type_text(cx.app(), "/account");
                            key(cx.app(), "enter");
                        });
                    }
                    2 if case == Case::Rollback && text.contains("Retry rollback") => {
                        phase = 3;
                        cx.app().defer(|cx| key(cx.app(), "r"));
                    }
                    3 if case == Case::Rollback
                        && text.contains("Restoring the original account") =>
                    {
                        assert_eq!(sent.len(), 1);
                        phase = 4;
                        trigger(Some(3));
                    }
                    4 if case == Case::Rollback && text.contains("Retry rollback") => {
                        assert_eq!(sent.len(), 1);
                        cx.quit();
                    }
                    2 if case == Case::Marker && text.contains("Demo green") => {
                        let markers = text
                            .lines()
                            .filter(|l| l.contains('▪') && l.contains("Demo"))
                            .collect::<Vec<_>>();
                        assert_eq!(markers.len(), 1, "{text}");
                        assert!(markers[0].contains("Demo blue"));
                        cx.quit();
                    }
                    2 if case == Case::Timing && text.contains("Timing · At turn end") => {
                        phase = 3;
                        cx.app().defer(|cx| {
                            key(cx.app(), "up");
                            key(cx.app(), "up");
                            key(cx.app(), "enter");
                        });
                    }
                    3 if case == Case::Timing && text.contains("Timing · Cancel active turn") => {
                        assert!(sent.is_empty());
                        phase = 4;
                        cx.app().defer(|cx| key(cx.app(), "enter"));
                    }
                    4 if case == Case::Timing => {
                        assert!(sent.is_empty(), "second Enter switched accounts: {sent:?}");
                        if text.contains("Timing · At turn end") {
                            cx.quit();
                        }
                    }
                    2 if case == Case::Cursor && on("Demo green") => {
                        phase = 3;
                        cx.app().defer(|cx| key(cx.app(), "down"));
                    }
                    3 if case == Case::Cursor && on("Demo red") => {
                        phase = 4;
                        revision = source.live_revision();
                        trigger(None);
                    }
                    4 if case == Case::Cursor && source.live_revision() > revision => {
                        phase = 5;
                        cx.app()
                            .defer(|cx| cx.app().defer(|cx| key(cx.app(), "enter")));
                    }
                    5 if case == Case::Cursor && !sent.is_empty() => {
                        assert_eq!(sent[0]["targetProfileId"], "red");
                        cx.quit();
                    }
                    2 if matches!(case,Case::Gap|Case::GapFailure|Case::SharedGap) && text.contains("Waiting for this turn to finish") => {
                        phase = 3;
                        revision = source.live_revision();
                        trigger(None);
                    }
                    3 if case==Case::GapFailure && source.live_revision()>revision=>{
                        assert!(!text.contains("Account switching is unavailable"),"{text}");
                        if text.contains("Could not confirm") {assert!(sent.is_empty());assert_eq!(calls.lock().unwrap().account_script.reads,2);cx.quit();}
                    }
                    3 if matches!(case,Case::Gap|Case::SharedGap)
                        && source.live_revision() > revision
                        && text.contains("Demo green") =>
                    {
                        assert_eq!(source.account_switch_state(FIRST),agentstudio_gateway_contract::session_commands_ext_wire::SessionAccountSwitchState::Idle);
                        assert_eq!(calls.lock().unwrap().account_script.reads, 2);
                        assert!(sent.is_empty());
                        cx.quit();
                    }
                    _ => {}
                }
                cx.app().request_redraw();
            });
        },
    );
}
#[test]
fn account_gap_shares_one_confirmation_with_composer() {
    exercise(Case::SharedGap)
}
