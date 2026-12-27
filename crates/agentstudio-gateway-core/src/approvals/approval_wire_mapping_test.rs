//! `approvals/R20` as the screen applies it, and the mapping of every question field kind.

use agentstudio_gateway_contract::local_approval_wire::{
    GatewayFieldAnswer, GatewayFieldValue, GatewayQuestionAnswer,
};
use serde_json::{Value, json};

use super::*;

fn view(offer_kind: &str, offer: Value, state: Value) -> RequestView {
    serde_json::from_value(json!({
        "kind": offer_kind,
        "requestId": "01938a3e-7c2d-7a11-8b22-3344556678b1",
        "sessionId": "01938a3e-7c2d-7a11-8b22-3344556677c1",
        "offer": offer,
        "state": state,
        "window": { "raisedAt": "2026-12-11T10:00:00Z", "deadline": "2026-12-11T11:00:00Z" },
    }))
    .unwrap()
}

fn waiting() -> Value {
    json!({ "kind": "waiting", "status": "pending" })
}

fn approval_with(effect: &str, lasts: Value) -> RequestView {
    view(
        "providerApproval",
        json!({
            "title": "Run it",
            "description": null,
            "subject": null,
            "options": [{ "id": 1, "label": "Choice", "effect": effect, "lasts": lasts }],
        }),
        waiting(),
    )
}

fn first_option_always(request: &RequestView) -> bool {
    let Some(GatewayWaitingApproval::ProviderApproval { options, .. }) = waiting_approval(request)
    else {
        panic!("not a waiting approval");
    };
    options[0].allow_always
}

#[test]
fn always_is_offered_only_for_an_allow_kept_until_changed() {
    // Arrange: one option per lifetime the adapter can state, and the decline twin.
    let cases = [
        ("allow", json!({ "kind": "thisRequest" }), false),
        (
            "allow",
            json!({ "kind": "thisTurn", "kept": "agentMemory" }),
            false,
        ),
        (
            "allow",
            json!({ "kind": "thisSession", "kept": "nowhere" }),
            false,
        ),
        ("allow", json!({ "kind": "notVerified" }), false),
        (
            "allow",
            json!({ "kind": "keptUntilChanged", "kept": "agentSettingsFile" }),
            true,
        ),
        (
            "allow",
            json!({ "kind": "keptUntilChanged", "kept": "agentRulesFile" }),
            true,
        ),
        (
            "decline",
            json!({ "kind": "keptUntilChanged", "kept": "agentRulesFile" }),
            false,
        ),
    ];

    for (effect, lasts, expected) in cases {
        // Act
        let offered = first_option_always(&approval_with(effect, lasts.clone()));

        // Assert
        assert_eq!(offered, expected, "{effect} {lasts}");
    }
}

#[test]
fn an_ended_request_is_not_waiting() {
    // Arrange: a request decided by another person.
    let ended = view(
        "providerApproval",
        json!({
            "title": "Run it", "description": null, "subject": null,
            "options": [{ "id": 1, "label": "Allow", "effect": "allow", "lasts": { "kind": "thisRequest" } }],
        }),
        json!({
            "kind": "ended",
            "ending": { "kind": "standing", "ending": { "kind": "decided", "by": { "kind": "person", "personId": "01938a3e-7c2d-7a11-8b22-334455667701" } } },
            "endedAt": "2026-12-11T10:05:00Z",
            "delivery": { "kind": "owed" },
        }),
    );

    // Act / Assert
    assert_eq!(waiting_approval(&ended), None);
}

#[test]
fn every_question_field_kind_reaches_the_screen() {
    // Arrange
    let choices = json!([{ "optionId": 1, "label": "Red" }, { "optionId": 2, "label": "Blue" }]);
    let question = view(
        "providerQuestion",
        json!({
            "prompt": "Pick",
            "fields": [
                { "kind": "text", "fieldId": 1, "label": "Name", "description": "who", "required": true },
                { "kind": "number", "fieldId": 2, "label": "Count", "description": null, "required": false },
                { "kind": "boolean", "fieldId": 3, "label": "Now", "description": null, "required": false },
                { "kind": "singleChoice", "fieldId": 4, "label": "One", "description": null, "required": true, "options": choices },
                { "kind": "multiChoice", "fieldId": 5, "label": "Some", "description": null, "required": false, "selection": { "options": choices, "min": 1, "max": 2 } },
            ],
        }),
        waiting(),
    );

    // Act
    let mapped = serde_json::to_value(waiting_approval(&question).unwrap()).unwrap();

    // Assert
    assert_eq!(
        mapped,
        json!({
            "kind": "providerQuestion",
            "requestId": "01938a3e-7c2d-7a11-8b22-3344556678b1",
            "prompt": "Pick",
            "fields": [
                { "kind": "text", "fieldId": 1, "label": "Name", "description": "who", "required": true },
                { "kind": "number", "fieldId": 2, "label": "Count", "description": null, "required": false },
                { "kind": "boolean", "fieldId": 3, "label": "Now", "description": null, "required": false },
                { "kind": "singleChoice", "fieldId": 4, "label": "One", "description": null, "required": true, "options": choices },
                { "kind": "multiChoice", "fieldId": 5, "label": "Some", "description": null, "required": false, "options": choices, "min": 1, "max": 2 },
            ],
        })
    );
}

#[test]
fn an_answer_central_cannot_carry_is_refused_where_it_enters() {
    // Arrange
    let option_zero = GatewayApprovalAnswer::Approval { option_id: 0 };
    let spelled_badly = GatewayApprovalAnswer::Question {
        answer: GatewayQuestionAnswer::Answered {
            fields: vec![GatewayFieldAnswer {
                field_id: 2,
                value: GatewayFieldValue::Number {
                    value: "1e3".to_owned(),
                },
            }],
        },
    };
    let fine = GatewayApprovalAnswer::Question {
        answer: GatewayQuestionAnswer::Answered {
            fields: vec![GatewayFieldAnswer {
                field_id: 2,
                value: GatewayFieldValue::Number {
                    value: "-12.5".to_owned(),
                },
            }],
        },
    };

    // Act / Assert
    assert!(central_answer(option_zero).is_err());
    assert!(central_answer(spelled_badly).is_err());
    assert_eq!(
        serde_json::to_value(central_answer(fine).unwrap()).unwrap(),
        json!({ "kind": "question", "answer": { "kind": "answered", "fields": [
            { "fieldId": 2, "value": { "kind": "number", "value": "-12.5" } }
        ] } })
    );
}
#[test]
fn waiting_kinds_never_disappear_from_a_mixed_list() {
    let old = approval_with("allow", json!({"kind":"thisRequest"}));
    let tool = view(
        "providerToolRequest",
        json!({
            "kind":"other","title":"Inspect","tool":null,"input":{"kind":"notReported"},
            "changes":[],"locations":[],"attachments":[],"texts":[],
            "options":[{"id":255,"label":"Allow","effect":"allow","lasts":{"kind":"thisRequest"}}]
        }),
        waiting(),
    );
    // A fourth RequestView variant cannot be built at this pin.
    let unknown = waiting_offer("unknown".into(), None, None, None);
    let items = [
        waiting_approval(&old).unwrap(),
        waiting_approval(&tool).unwrap(),
        unknown,
    ];
    let wire = serde_json::to_vec(&items).unwrap();
    let decoded: Vec<GatewayWaitingApproval> = serde_json::from_slice(&wire).unwrap();
    assert_eq!(items.as_slice(), decoded);
    assert!(matches!(decoded.as_slice(),[
        GatewayWaitingApproval::ProviderApproval {..},
        GatewayWaitingApproval::ProviderToolRequest {input:GatewayToolInput::NotReported {},..},
        GatewayWaitingApproval::NotShown {request_id}
    ] if request_id=="unknown"));
}

#[test]
fn every_tool_kind_reaches_the_dialog_wire_without_changes() {
    use agentstudio_test_support::tool_request_cases::{
        exercise_tool_requests, expected_tool_request,
    };
    exercise_tool_requests(|kind, _, input, payload, _, _| {
        let request = view(
            "providerToolRequest",
            json!({
                "kind":kind,"title":"Review","tool":"run\nit","input":{"kind":"reported","json":input},
                "changes":[{"path":"a","oldText":"old\nline","newText":"new\ntext"},
                           {"path":"b","oldText":null,"newText":""}],
                "texts":[payload,"   ","{\"raw\":1.0}"],
                "locations":[{"path":"x","line":42},{"path":"y","line":null}],
                "attachments":[{"kind":"image","name":"shot.png","size":1500000},
                               {"kind":"terminal","name":null,"size":null}],
                "options":[{"id":255,"label":"Once","effect":"allow","lasts":{"kind":"thisRequest"}},
                           {"id":254,"label":"Always","effect":"allow","lasts":{"kind":"keptUntilChanged","kept":"agentSettingsFile"}},
                           {"id":17,"label":"No","effect":"decline","lasts":{"kind":"thisRequest"}}]
            }),
            waiting(),
        );
        let actual = waiting_approval(&request).unwrap();
        let expected: GatewayWaitingApproval =
            serde_json::from_value(expected_tool_request(kind, input, payload)).unwrap();
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
    });
}
