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
    if name == "session_account_options" {
        return json!({"routingMode":"proxyV1Affinity","currentProfileId":"blue","currentLabel":"Demo blue","turnActive":false,"turnStalledOnQuota":false,"switchState":{"kind":"idle"},"accounts":[{"profileId":"green","label":"Demo green","isCurrent":false,"eligibility":{"kind":"floorProtected"},"quotaSummary":{"remainingBasisPoints":500,"floorBasisPoints":1000,"stale":false}},{"profileId":"red","label":"Demo red","isCurrent":false,"eligibility":{"kind":"disabled"}}],"canSwitchInPlace":true,"requiresSingleChatMove":false,"supportedTimings":["atTurnEnd","cancelActiveTurnAndContinue"]});
    }
    calls.actions.push(args.clone());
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
