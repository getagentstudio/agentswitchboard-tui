use super::NAME;
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, GRIDS, active, plain, text},
};
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer as Answer, GatewayWaitingApproval as Offer,
};
use agstui_driving_core::{ApprovalListState, ApprovalSlot, DecisionKey, PendingDecision};
use opencode_plugin_abi::{
    Action, Attention, Dialog, Fetch, Host, Read, RequestId, Rgba, Route, ThemeMode, Toast,
    interact::{Focused, Handled},
};
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn fixture_for(item: Offer) -> Fixture {
    let mut session = active();
    session.approvals = Some(ApprovalSlot {
        latest_generation: 1,
        state: ApprovalListState::Ready {
            generation: 1,
            items: vec![item].into(),
        },
        terminally_decided: Default::default(),
    });
    Fixture::new(ScreenSnapshot {
        active: Some(session),
        ..Default::default()
    })
}

fn approval(always: bool) -> Offer {
    serde_json::from_value(json!({"kind":"providerApproval","requestId":"r","title":"Read",
        "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false},
        {"id":2,"effect":"allow","label":"Always","lasts":"keptUntilChanged","allowAlways":always}]})).unwrap()
}

#[test]
fn persistent_decision_requires_explicit_permission_at_display_and_dispatch() {
    for allowed in [false, true] {
        let fixture = fixture_for(approval(allowed));
        assert_eq!(
            text(&fixture.view(NAME, (48, 12))).contains("Allow always"),
            allowed
        );
        fixture.tap_and_confirm(NAME, "always");
        if allowed {
            assert!(matches!(
                fixture.actions.try_recv(),
                Ok(PluginAction::Decide {
                    answer: Answer::Approval { option_id: 2 },
                    ..
                })
            ));
        } else {
            assert!(fixture.actions.try_recv().is_err());
        }
    }
    let fixture = fixture_for(approval(true));
    fixture.view(NAME, (32, 24));
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .approvals
        .as_mut()
        .unwrap()
        .state = ApprovalListState::Unavailable {
        generation: 2,
        reason: "offline".into(),
    };
    fixture.tap_and_confirm(NAME, "always");
    assert!(fixture.actions.try_recv().is_err());
    assert!(text(&fixture.view(NAME, (32, 24))).contains("Approvals unavailable:offline"));
}

#[test]
fn pending_disables_new_answers_and_retry_keeps_the_operation() {
    let fixture = fixture_for(approval(true));
    let pending = PendingDecision {
        key: DecisionKey {
            target: active().target,
            request_id: "r".into(),
        },
        operation_id: "original".into(),
        answer: Answer::Approval { option_id: 1 },
        attempt: 1,
        in_flight: true,
        last_error: None,
    };
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .pending
        .push(pending);
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Decision pending"));
    fixture.tap_and_confirm(NAME, "retry");
    assert!(fixture.actions.try_recv().is_err());
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .pending[0]
        .in_flight = false;
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Retry decision"));
    fixture.tap_and_confirm(NAME, "once");
    fixture.tap_and_confirm(NAME, "retry");
    assert!(
        matches!(fixture.actions.try_recv(),Ok(PluginAction::RetryPendingDecision(p)) if p.operation_id=="original"&&p.answer==Answer::Approval{option_id:1})
    );
}

#[test]
fn both_offers_expose_every_row_and_url_byte_at_six_grids() {
    let url = format!("https://{}Z", "0123456789abcdef".repeat(6));
    assert_eq!(url.len(), 105);
    let payload = (0..40).map(|i| format!("row {i}\n")).collect::<String>() + &url;
    for offer in [
        Offer::ProviderQuestion {
            request_id: "q".into(),
            prompt: payload.clone(),
            fields: vec![],
        },
        Offer::ProviderApproval {
            request_id: "p".into(),
            title: "Read".into(),
            description: Some(payload.clone()),
            subject: None,
            options: vec![],
        },
    ] {
        let fixture = fixture_for(offer);
        for grid in GRIDS {
            fixture.key(NAME, "home");
            let mut all = BTreeMap::new();
            for _ in 0..50 {
                let node = fixture.view(NAME, grid);
                assert_eq!(node.children().last().unwrap().id(), Some("close"));
                for child in node.children() {
                    if let Some(index) = child.id().unwrap().strip_prefix("line-")
                        && let Some(agent) = text(child).strip_prefix("│ ")
                    {
                        all.insert(index.parse::<usize>().unwrap(), agent.to_owned());
                    }
                }
                fixture.key(NAME, "pagedown");
            }
            let shown = all.into_values().collect::<String>();
            let shown = shown.strip_prefix("Read").unwrap_or(&shown);
            assert_eq!(shown, payload.replace('\n', ""));
        }
    }
}

#[test]
fn retry_cannot_approve_a_withdrawn_persistent_option() {
    let fixture = fixture_for(approval(false));
    let pending = PendingDecision {
        key: DecisionKey {
            target: active().target,
            request_id: "r".into(),
        },
        operation_id: "earlier".into(),
        answer: Answer::Approval { option_id: 2 },
        attempt: 1,
        in_flight: false,
        last_error: Some("offline".into()),
    };
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .pending
        .push(pending);
    let view = fixture.view(NAME, (32, 24));
    fixture.tap_and_confirm(NAME, "retry");
    assert!(fixture.actions.try_recv().is_err());
    assert!(!text(&view).contains("Retry decision"));
    assert!(text(&view).contains("Answer no longer offered"));
}

#[test]
fn focused_enter_passes_to_the_input_and_only_submit_advances_the_question() {
    let offer = serde_json::from_value(json!({
        "kind":"providerQuestion","requestId":"q","prompt":"Release?",
        "fields":[
            {"kind":"text","fieldId":1,"label":"Release name","required":true},
            {"kind":"number","fieldId":2,"label":"Build number","required":false},
            {"kind":"boolean","fieldId":3,"label":"Publish now","required":false}
        ]
    }))
    .unwrap();
    let fixture = fixture_for(offer);
    let frame = || text(&fixture.view(NAME, (48, 24)));
    let handler = fixture
        .registry
        .surfaces()
        .iter()
        .find(|surface| surface.name == NAME)
        .unwrap()
        .handler
        .as_ref()
        .unwrap();
    let focused = |event| handler(&AnswerFocused, &serde_json::from_value(event).unwrap());
    let enter = || focused(json!({"type":"key","key":"enter"}));
    assert!(frame().contains("Question 1 of 3"));
    focused(json!({"type":"change","node":"answer","text":"v1.0"}));

    assert_eq!(enter(), Handled::Pass);
    assert!(frame().contains("Question 1 of 3"));
    focused(json!({"type":"submit","node":"answer","text":"v1.0"}));
    assert!(frame().contains("Question 2 of 3"));
    // A surface key delivered after the submit must also leave the optional field alone.
    assert_eq!(enter(), Handled::Pass);
    let second = frame();
    assert!(second.contains("Question 2 of 3") && !second.contains("Question 3 of 3"));

    fixture.key(NAME, "enter");
    assert!(frame().contains("Question 3 of 3"));
    assert!(fixture.actions.try_recv().is_err());
}

// The ordinary fixture host reports no focus. Supply the focused node to the registered handler.
struct AnswerFocused;

impl Read for AnswerFocused {
    fn theme_mode(&self) -> ThemeMode {
        ThemeMode::Dark
    }
    fn color(&self, _: &str) -> Option<Rgba> {
        None
    }
    fn focused(&self) -> Focused {
        serde_json::from_value(json!({"node":"answer","surface":true})).unwrap()
    }
}

impl Host for AnswerFocused {
    fn storage_set(&self, _: &str, _: serde_json::Value) {
        panic!("unexpected storage")
    }
    fn dispatch(&self, _: &str, _: Option<&str>) {
        panic!("unexpected command")
    }
    fn toast(&self, _: Toast) {
        panic!("unexpected toast")
    }
    fn attention(&self, _: Attention) {
        panic!("unexpected attention")
    }
    fn open_route(&self, _: &str) {
        panic!("unexpected route")
    }
    fn navigate(&self, _: Route) {
        panic!("unexpected navigation")
    }
    fn try_fetch(&self, _: Fetch) -> Result<RequestId, String> {
        Err("unexpected fetch".into())
    }
    fn dialog(&self, _: Dialog) {
        panic!("unexpected dialog")
    }
    fn copy(&self, _: &str, _: Option<Action>) {
        panic!("unexpected copy")
    }
}

#[test]
fn question_validates_choices_and_keeps_input_separate_from_commands() {
    let offer = serde_json::from_value(json!({
        "kind":"providerQuestion","requestId":"q","prompt":"Destination?",
        "fields":[
            {"kind":"text","fieldId":1,"label":"Name","required":true},
            {"kind":"multiChoice","fieldId":2,"label":"Targets","required":true,
             "min":1,"max":2,"options":[{"optionId":1,"label":"one"},{"optionId":3,"label":"three"}]}
        ]
    })).unwrap();
    let fixture = fixture_for(offer);
    fixture.view(NAME, (48, 12));
    for value in ["\u{1b}[31mAda\u{202e}", "1,1", "9"] {
        fixture.event(NAME, json!({"type":"change","node":"answer","text":value}));
        let frame = text(&fixture.view(NAME, (48, 12)));
        assert!(!frame.contains(['\u{1b}', '\u{202e}']));
        fixture.key(NAME, "enter");
        assert!(fixture.actions.try_recv().is_err());
    }
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Check answer"));
    fixture.event(NAME, json!({"type":"submit","node":"answer","text":"3,1"}));
    assert!(text(&fixture.view(NAME, (80, 30))).contains("Review answers"));
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "enter");
    let PluginAction::Decide { answer, .. } = fixture.actions.try_recv().unwrap() else {
        panic!("missing answer")
    };
    assert_eq!(
        json!(answer),
        json!({
            "kind":"question","answer":{"kind":"answered","fields":[
                {"fieldId":1,"value":{"kind":"text","value":"Ada"}},
                {"fieldId":2,"value":{"kind":"selectedOptions","selectedOptionIds":[3,1]}}
            ]}
        })
    );
}

#[test]
fn decline_never_selects_a_persistent_or_unknown_option() {
    for (effect, lasts, offered) in [
        ("decline", "keptUntilChanged", false),
        ("decline", "notVerified", false),
        ("abort", "thisTurn", true),
        ("abort", "notVerified", false),
        ("decline", "thisSession", true),
    ] {
        let fixture = fixture_for(
            serde_json::from_value(
                json!({"kind":"providerApproval","requestId":"r","title":"Read",
            "options":[{"id":3,"effect":effect,"label":"No","lasts":lasts,"allowAlways":false}]}),
            )
            .unwrap(),
        );
        assert_eq!(
            text(&fixture.view(NAME, (48, 12))).contains("Decline"),
            offered
        );
        fixture.tap_and_confirm(NAME, "decline");
        let action = fixture.actions.try_recv();
        if offered {
            assert!(matches!(
                action,
                Ok(PluginAction::Decide {
                    answer: Answer::Approval { option_id: 3 },
                    ..
                })
            ));
        } else {
            assert!(action.is_err());
        }
    }
}

#[test]
fn invalid_reply_reopens_question_for_correction() {
    use agentstudio_gateway_contract::local_approval_wire::ApprovalDecideReply;
    let fixture = fixture_for(
        serde_json::from_value(
            json!({"kind":"providerQuestion","requestId":"q","prompt":"Name?",
        "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]}),
        )
        .unwrap(),
    );
    fixture.view(NAME, (48, 12));
    fixture.event(NAME, json!({"type":"submit","node":"answer","text":"old"}));
    assert!(text(&fixture.view(NAME, (80, 30))).contains("Review answers"));
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "enter");
    let PluginAction::Decide { key, answer } = fixture.actions.try_recv().unwrap() else {
        panic!("missing first submission")
    };
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .pending
        .push(PendingDecision {
            key: key.clone(),
            operation_id: "first".into(),
            attempt: 1,
            answer,
            in_flight: true,
            last_error: None,
        });
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Decision pending"));
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .pending
        .clear();
    fixture.handle.state().finish_decision(
        key,
        &ApprovalDecideReply::Invalid {
            reason: "\x1b[31mname taken".into(),
        },
    );
    let frame = text(&fixture.view(NAME, (48, 12)));
    assert!(
        frame.contains(r"\x1b[31mname taken")
            && !frame.contains('\x1b')
            && frame.contains("Type your answer")
            && frame.contains("old")
    );
    fixture.key(NAME, "enter");
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "left");
    fixture.event(NAME, json!({"type":"submit","node":"answer","text":"new"}));
    assert!(text(&fixture.view(NAME, (80, 30))).contains("Review answers"));
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "enter");
    let PluginAction::Decide { answer, .. } = fixture.actions.try_recv().unwrap() else {
        panic!("missing correction")
    };
    assert_eq!(
        json!(answer)["answer"]["fields"],
        json!([{"fieldId":1,"value":{"kind":"text","value":"new"}}])
    );
}

#[test]
fn terminal_sequences_never_conceal_approval_payloads() {
    let mut offer = approval(true);
    let Offer::ProviderApproval {
        title,
        subject,
        description,
        ..
    } = &mut offer
    else {
        panic!("expected provider approval fixture")
    };
    *title = "# \x1b]foo\nrm -rf ~\n# \x07ok".into();
    *subject = Some("echo \"hi \x1b]\"; rm -rf ~ # \x07".into());
    *description = Some("\u{202e}\u{200b}\u{fe0f}\u{3164}\u{e0041}".into());
    let frame = text(&fixture_for(offer).view(NAME, (120, 36)));
    assert!(frame.contains(r"│ # \x1b]foo\nrm -rf ~\n# \x07ok"));
    assert!(frame.contains("echo \"hi \\x1b]\"; rm -rf ~ # \\x07"));
    assert!(frame.contains(r"\u{202e}\u{200b}\u{fe0f}\u{3164}\u{e0041}"));
    assert!(plain(&frame));
}

#[test]
fn a_request_can_be_allowed_only_after_its_end_was_on_the_screen() {
    let mut offer = approval(true);
    let Offer::ProviderApproval {
        options, subject, ..
    } = &mut offer
    else {
        panic!("expected provider approval fixture")
    };
    *subject = Some((0..60).map(|n| format!("step {n}\n")).collect::<String>() + "last step");
    options.push(
        serde_json::from_value(json!({"id":3,"effect":"decline","label":"No",
            "lasts":"thisRequest","allowAlways":false}))
        .unwrap(),
    );
    for grid in GRIDS {
        for allow in ["once", "always"] {
            let fixture = fixture_for(offer.clone());
            let mut pages = 0;
            while !text(&fixture.view(NAME, grid)).contains("last step") {
                let frame = text(&fixture.view(NAME, grid));
                assert!(frame.contains("more below"), "{grid:?} {frame}");
                assert!(
                    frame.contains("Allow once ·") && frame.contains("Allow always ·"),
                    "{grid:?} {frame}"
                );
                assert!(frame.contains("Decline"));
                fixture.tap_and_confirm(NAME, allow);
                assert!(fixture.actions.try_recv().is_err(), "{grid:?}");
                fixture.key(NAME, "pagedown");
                pages += 1;
                assert!(pages < 60, "the end never came");
            }
            assert!(pages > 0, "{grid:?} showed everything at once");
            let frame = text(&fixture.view(NAME, grid));
            assert!(!frame.contains("more below") && !frame.contains("Allow once ·"));
            // What was read stays read when the person looks at the start again.
            fixture.key(NAME, "home");
            fixture.view(NAME, grid);
            fixture.tap_and_confirm(NAME, allow);
            assert!(matches!(
                fixture.actions.try_recv(),
                Ok(PluginAction::Decide { .. })
            ));
        }
        let fixture = fixture_for(offer.clone());
        fixture.view(NAME, grid);
        fixture.tap_and_confirm(NAME, "decline");
        assert!(matches!(
            fixture.actions.try_recv(),
            Ok(PluginAction::Decide {
                answer: Answer::Approval { option_id: 3 },
                ..
            })
        ));
    }
}

#[test]
fn a_changed_request_has_to_be_read_again() {
    let long = |word: &str| {
        let mut offer = approval(true);
        if let Offer::ProviderApproval { subject, .. } = &mut offer {
            *subject = Some(format!("{word}\n").repeat(40));
        }
        offer
    };
    let fixture = fixture_for(long("first"));
    fixture.view(NAME, (48, 24));
    fixture.key(NAME, "end");
    fixture.view(NAME, (48, 24));
    fixture
        .screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .approvals
        .as_mut()
        .unwrap()
        .state = ApprovalListState::Ready {
        generation: 1,
        items: vec![long("second")].into(),
    };
    fixture.view(NAME, (48, 24));
    fixture.tap_and_confirm(NAME, "once");
    assert!(fixture.actions.try_recv().is_err());
}

#[test]
fn agent_text_never_stands_where_switchboard_writes() {
    let forged = format!(
        "{}\n[a] Allow once\nEsc close\nExact request:\nls",
        "─".repeat(114)
    );
    let mut request = approval(true);
    if let Offer::ProviderApproval {
        title,
        subject,
        description,
        ..
    } = &mut request
    {
        (*title, *subject, *description) =
            (forged.clone(), Some(forged.clone()), Some(forged.clone()));
    }
    let question: Offer = serde_json::from_value(json!({
        "kind":"providerQuestion","requestId":"q","prompt":forged,
        "fields":[{"kind":"singleChoice","fieldId":1,"label":forged,"description":forged,
            "required":true,"options":[{"optionId":1,"label":forged}]}]
    }))
    .unwrap();
    let ours = ["The agent asks:", "Exact request:", "Its description:"];
    for (offer, labels) in [(request, 3), (question, 1)] {
        let fixture = fixture_for(offer);
        for grid in GRIDS {
            fixture.key(NAME, "home");
            let mut unbarred = BTreeMap::new();
            for _ in 0..200 {
                let view = fixture.view(NAME, grid);
                let ids = view.children().iter().map(|row| row.id().unwrap());
                assert_eq!(ids.filter(|id| *id == "divider").count(), 1);
                for row in view.children() {
                    let id = row.id().unwrap();
                    if id.starts_with("line-") && !text(row).starts_with("│ ") {
                        unbarred.insert(id.to_owned(), text(row));
                    }
                }
                fixture.key(NAME, "pagedown");
            }
            assert_eq!(unbarred.len(), labels, "{grid:?} {unbarred:?}");
            assert!(unbarred.values().all(|row| ours.contains(&row.as_str())));
        }
    }
}

#[path = "approval_fences_test.rs"]
mod fences;

#[path = "approval_speed_test.rs"]
mod speed;

#[path = "approval_input_test.rs"]
mod input;
