use super::{Answer, NAME, PluginAction, approval, fixture_for, json, text};

#[test]
fn approval_prose_and_paste_never_authorize_a_command() {
    for input in [
        "please make it quick".into(),
        (' '..='~').collect::<String>(),
        "🥝é界".into(),
    ] {
        let fixture = fixture_for(approval(true));
        fixture.view(NAME, (80, 30));
        for c in input.chars() {
            fixture.event(NAME, json!({"type":"key","key":c,"text":c}));
            assert!(fixture.actions.try_recv().is_err(), "decided on {c}");
        }
        fixture.event(NAME, json!({"type":"paste","text":input}));
        fixture.key(NAME, "enter");
        assert!(fixture.actions.try_recv().is_err());
    }
}

#[test]
fn approval_requires_selection_then_confirmation() {
    for (arrow, id) in [("down", 1), ("right", 1), ("up", 2), ("left", 2)] {
        let fixture = fixture_for(approval(true));
        fixture.view(NAME, (80, 30));
        fixture.key(NAME, "enter");
        assert!(fixture.actions.try_recv().is_err());
        assert!(text(&fixture.view(NAME, (80, 30))).contains("Choose first"));
        fixture.key(NAME, arrow);
        assert!(fixture.actions.try_recv().is_err());
        fixture.key(NAME, "enter");
        assert!(
            matches!(fixture.actions.try_recv(), Ok(PluginAction::Decide {
            answer: Answer::Approval { option_id }, ..
        }) if option_id == id)
        );
        fixture.key(NAME, "enter");
        assert!(fixture.actions.try_recv().is_err());
    }
}

#[test]
fn typing_after_selection_disarms_allow_decline_and_retry() {
    use super::{DecisionKey, PendingDecision, active};
    for retry in [false, true] {
        for key in ["down", "up"] {
            for input in ["please make it quick", "a", "w", "d", "r", "\nallow\n"] {
                let fixture=fixture_for(serde_json::from_value(json!({
                    "kind":"providerToolRequest","requestId":"r","toolKind":"execute","title":"Read","tool":"test",
                    "input":{"kind":"reported","json":"{}"},"changes":[],"texts":[],"locations":[],"attachments":[],
                    "options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false},
                    {"id":2,"effect":"decline","label":"No","lasts":"thisRequest","allowAlways":false}]})).unwrap());
                if retry {
                    fixture
                        .screen
                        .lock()
                        .unwrap()
                        .active
                        .as_mut()
                        .unwrap()
                        .pending
                        .push(PendingDecision {
                            key: DecisionKey {
                                target: active().target,
                                request_id: "r".into(),
                            },
                            operation_id: "original".into(),
                            answer: Answer::Approval { option_id: 1 },
                            attempt: 1,
                            in_flight: false,
                            last_error: None,
                        });
                }
                fixture.view(NAME, (120, 36));
                fixture.key(NAME, key);
                let selected = text(&fixture.view(NAME, (120, 36)));
                assert!(selected.contains(if retry {
                    "> Retry decision"
                } else if key == "down" {
                    "> Allow once"
                } else {
                    "> Decline"
                }));
                let event = if input.len() == 1 {
                    json!({"type":"key","key":input,"text":input})
                } else {
                    json!({"type":"paste","text":input})
                };
                fixture.event(NAME, event);
                fixture.key(NAME, "enter");
                assert!(fixture.actions.try_recv().is_err(), "{input} retry={retry}");
            }
        }
    }
}

#[test]
fn navigating_questions_keeps_drafts_until_a_separate_review_step() {
    let fixture = fixture_for(
        serde_json::from_value(json!({
            "kind":"providerQuestion","requestId":"q","prompt":"Preferences?",
            "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true},
                      {"kind":"text","fieldId":2,"label":"Color","required":true}]
        }))
        .unwrap(),
    );
    let view = || text(&fixture.view(NAME, (80, 30)));
    assert!(view().contains("Question 1 of 2"));
    fixture.event(NAME, json!({"type":"paste","text":"Ada"}));
    fixture.key(NAME, "tab");
    assert!(view().contains("Question 2 of 2"));
    fixture.event(NAME, json!({"type":"paste","text":"Blue"}));
    fixture.key(NAME, "shift+tab");
    assert!(view().contains("Ada"));
    fixture.event(NAME, json!({"type":"closed","surface":NAME}));
    assert!(view().contains("Ada"));
    fixture.key(NAME, "enter");
    assert!(view().contains("Blue"));
    fixture.key(NAME, "enter");
    let review = view();
    assert!(review.contains("Ada") && review.contains("Blue"));
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "enter");
    let Ok(PluginAction::Decide { answer, .. }) = fixture.actions.try_recv() else {
        panic!("review confirmation missing")
    };
    assert_eq!(
        json!(answer)["answer"]["fields"],
        json!([
            {"fieldId":1,"value":{"kind":"text","value":"Ada"}},
            {"fieldId":2,"value":{"kind":"text","value":"Blue"}}
        ])
    );
}

#[test]
fn each_request_retains_its_own_answer_and_other_stays_with_its_question() {
    use super::ApprovalListState;
    let ask = |request: &str| {
        serde_json::from_value(json!({
        "kind":"providerQuestion","requestId":request,"prompt":request,
        "fields":[{"kind":"singleChoice","fieldId":1,"label":"Mode","required":false,
                   "options":[{"optionId":1,"label":"Code"}]},
                  {"kind":"text","fieldId":2,"label":"Other","required":false},
                  {"kind":"text","fieldId":3,"label":"Notes","required":true}]}))
        .unwrap()
    };
    let fixture = fixture_for(ask("alpha"));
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
        items: vec![ask("alpha"), ask("beta")].into(),
    };
    let view = || text(&fixture.view(NAME, (80, 30)));
    let field =
        |value: &str| fixture.event(NAME, json!({"type":"change","node":"answer","text":value}));
    assert!(view().contains("Question 1 of 2"));
    fixture.key(NAME, "tab");
    let other = view();
    assert!(other.contains("Question 1 of 2") && other.contains("Mode · Other"));
    field("research");
    fixture.key(NAME, "f7");
    let beta = view();
    assert!(beta.contains("beta") && !beta.contains("research"));
    field("1");
    fixture.key(NAME, "f7");
    assert!(view().contains("research"));
    fixture.key(NAME, "enter");
    assert!(view().contains("Question 2 of 2"));
    field("notes");
    fixture.key(NAME, "enter");
    let review = view();
    assert!(review.contains("research") && review.contains("notes"));
    assert!(fixture.actions.try_recv().is_err());
    fixture.key(NAME, "enter");
    let Ok(PluginAction::Decide { key, answer }) = fixture.actions.try_recv() else {
        panic!("no answer")
    };
    assert_eq!(key.request_id, "alpha");
    assert_eq!(
        json!(answer)["answer"]["fields"],
        json!([
            {"fieldId":2,"value":{"kind":"text","value":"research"}},
            {"fieldId":3,"value":{"kind":"text","value":"notes"}}
        ])
    );
}
