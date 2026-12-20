use super::NAME;
use crate::{
    PluginAction, ScreenSnapshot,
    fixture::{Fixture, GRIDS, active, text},
};
use agentstudio_gateway_contract::local_approval_wire::{
    GatewayApprovalAnswer as Answer, GatewayWaitingApproval as Offer,
};
use agstui_driving_core::{ApprovalListState, ApprovalSlot, DecisionKey, PendingDecision};
use serde_json::json;
use std::collections::BTreeMap;

pub(super) fn fixture_for(item: Offer) -> Fixture {
    let mut session = active();
    session.approvals = Some(ApprovalSlot {
        latest_generation: 1,
        state: ApprovalListState::Ready {
            generation: 1,
            items: vec![item],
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
        fixture.key(NAME, "w");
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
    fixture.key(NAME, "w");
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
    fixture.key(NAME, "r");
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
    fixture.key(NAME, "a");
    fixture.key(NAME, "r");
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
            title: payload.clone(),
            description: None,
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
                    if let Some(index) = child.id().unwrap().strip_prefix("line-") {
                        all.insert(index.parse::<usize>().unwrap(), text(child));
                    }
                }
                fixture.key(NAME, "j");
            }
            assert_eq!(
                all.into_values().collect::<String>(),
                payload.replace('\n', "")
            );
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
    fixture.key(NAME, "r");
    assert!(fixture.actions.try_recv().is_err());
    assert!(!text(&view).contains("Retry decision"));
    assert!(text(&view).contains("Offer changed"));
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
    assert!(text(&fixture.view(NAME, (48, 12))).contains("Invalid #2"));
    fixture.event(NAME, json!({"type":"submit","node":"answer","text":"3,1"}));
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
