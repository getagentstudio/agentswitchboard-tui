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
    fixture.key(NAME, "right");
    assert!(view().contains("Question 1 of 2"));
    fixture.key(NAME, "tab");
    assert!(view().contains("Question 2 of 2"));
    for arrow in ["left", "up", "right"] {
        fixture.key(NAME, arrow);
        assert!(view().contains("Question 2 of 2"));
    }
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
    assert!(view().contains("Other…"));
    fixture.tap(NAME, "choice-1");
    fixture.key(NAME, "enter");
    let other = view();
    assert!(other.contains("Question 1 of 2") && other.contains("Mode · Other"));
    field("research");
    fixture.tap(NAME, "next-request");
    let beta = view();
    assert!(beta.contains("beta") && !beta.contains("research"));
    fixture.tap(NAME, "choice-0");
    fixture.tap(NAME, "next-request");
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

#[test]
fn single_answer_sends_on_submit_but_never_on_navigation() {
    for width in [38, 120] {
        let fixture = fixture_for(
            serde_json::from_value(json!({
                "kind":"providerQuestion","requestId":"q","prompt":"Name?",
                "fields":[{"kind":"text","fieldId":1,"label":"Name","required":true}]
            }))
            .unwrap(),
        );
        let screen = text(&fixture.view(NAME, (width, 24)));
        assert!(screen.contains("Enter send") && !screen.contains("review"));
        fixture.event(NAME, json!({"type":"change","node":"answer","text":"Ada"}));
        for key in ["right", "tab"] {
            fixture.key(NAME, key);
            assert!(fixture.actions.try_recv().is_err());
        }
        fixture.event(NAME, json!({"type":"submit","node":"answer","text":"Ada"}));
        let Ok(PluginAction::Decide { answer, .. }) = fixture.actions.try_recv() else {
            panic!("no answer")
        };
        assert_eq!(
            json!(answer)["answer"]["fields"],
            json!([{"fieldId":1,"value":{"kind":"text","value":"Ada"}}])
        );
        assert!(fixture.actions.try_recv().is_err());
    }
}
#[test]
fn choosing_next_keeps_the_offer_unanswered() {
    use super::ApprovalListState;
    for width in [38, 120] {
        let f = fixture_for(approval(false));
        let second=serde_json::from_value(json!({"kind":"providerApproval","requestId":"other","title":"Other request","options":[{"id":1,"effect":"allow","label":"Once","lasts":"thisRequest","allowAlways":false}]})).unwrap();
        f.screen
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
            items: vec![approval(false), second].into(),
        };
        let view = f.view(NAME, (width, 24));
        assert!(
            view.children()
                .iter()
                .any(|node| node.id() == Some("next-request") && text(node).contains("Next"))
        );
        f.key(NAME, "up");
        f.key(NAME, "enter");
        assert!(text(&f.view(NAME, (width, 24))).contains("Other request"));
        f.tap(NAME, "next-request");
        assert!(text(&f.view(NAME, (width, 24))).contains("Approval 1/2"));
        assert!(f.actions.try_recv().is_err());
    }
}

#[test]
fn choice_rows_send_only_confirmed_option_ids() {
    for width in [38, 120] {
        for multiple in [false, true] {
            let mut field = json!({"kind":"singleChoice","fieldId":4,"label":"Pick","required":true,"options":[{"optionId":89,"label":"Garden"},{"optionId":97,"label":"Kitchen"}]});
            if multiple {
                field["kind"] = "multiChoice".into();
                field["min"] = 1.into();
                field["max"] = 2.into();
            }
            let fixture=fixture_for(serde_json::from_value(json!({"kind":"providerQuestion","requestId":"q","prompt":"Rooms","fields":[field]})).unwrap());
            let view = || text(&fixture.view(NAME, (width, 24)));
            let screen = view();
            assert!(
                screen.contains("Garden")
                    && screen.contains("Kitchen")
                    && !screen.contains("89")
                    && !screen.contains("97")
                    && !screen.contains("Type"),
                "{screen}"
            );
            fixture.event(NAME, json!({"type":"change","node":"answer","text":"89"}));
            fixture.key(NAME, "down");
            if multiple {
                assert!(screen.contains("multiple"), "{screen}");
                fixture.key(NAME, "right");
                fixture.tap(NAME, "choice-0");
            } else if width == 38 {
                fixture.tap(NAME, "choice-1");
            }
            assert!(fixture.actions.try_recv().is_err());
            assert!(view().contains("Kitchen"));
            fixture.key(NAME, "enter");
            let PluginAction::Decide { answer, .. } = fixture.actions.try_recv().unwrap() else {
                panic!("missing choice")
            };
            assert_eq!(
                json!(answer)["answer"]["fields"][0]["value"]["selectedOptionIds"],
                if multiple {
                    json!([97, 89])
                } else {
                    json!([97])
                }
            );
            assert!(fixture.actions.try_recv().is_err());
        }
    }
}

#[test]
fn standalone_choice_needs_a_mark_or_completed_other() {
    for required in [false, true] {
        for multi in [false, true] {
            for other in [false, true] {
                let mut field = json!({"kind":"singleChoice","fieldId":1,"label":"Mode","required":required,"options":[{"optionId":1,"label":"Code"}]});
                if multi {
                    field["kind"] = "multiChoice".into();
                    field["min"] = 1.into();
                    field["max"] = 1.into();
                }
                let f=fixture_for(serde_json::from_value(json!({"kind":"providerQuestion","requestId":"q","prompt":"Mode?","fields":[field,{"kind":"text","fieldId":2,"label":"Other","required":false}]})).unwrap());
                let view = || text(&f.view(NAME, (38, 24)));
                assert!(view().contains("Code"));
                f.key(NAME, "enter");
                assert!(f.actions.try_recv().is_err());
                assert!(view().contains("Choose an answer first."));
                if other {
                    f.tap(NAME, "choice-1");
                } else {
                    f.key(NAME, "right");
                }
                assert!(!view().contains("Choose an answer first."));
                f.key(NAME, "enter");
                if other {
                    assert!(view().contains("Mode · Other"));
                    f.event(NAME, json!({"type":"submit","node":"answer","text":""}));
                    assert!(f.actions.try_recv().is_err());
                    assert!(view().contains("Write an answer first."));
                    f.event(
                        NAME,
                        json!({"type":"change","node":"answer","text":"custom"}),
                    );
                    assert!(!view().contains("Write an answer first."));
                    f.event(
                        NAME,
                        json!({"type":"submit","node":"answer","text":"custom"}),
                    );
                }
                let PluginAction::Decide { answer, .. } = f.actions.try_recv().unwrap() else {
                    panic!("missing answer")
                };
                assert_eq!(
                    json!(answer)["answer"]["fields"][0]["fieldId"],
                    if other { 2 } else { 1 }
                );
                assert!(f.actions.try_recv().is_err());
            }
        }
    }
}

#[test]
fn two_other_fields_advance_immediately_but_review_waits_for_a_fresh_confirmation() {
    use std::sync::atomic::Ordering;
    let f=fixture_for(serde_json::from_value(json!({"kind":"providerQuestion","requestId":"q","prompt":"Options","fields":[
        {"kind":"singleChoice","fieldId":1,"label":"First","required":false,"options":[{"optionId":1,"label":"One"}]},
        {"kind":"text","fieldId":2,"label":"Other","required":false},
        {"kind":"singleChoice","fieldId":3,"label":"Second","required":false,"options":[{"optionId":1,"label":"Two"}]},
        {"kind":"text","fieldId":4,"label":"Other","required":false}
    ]})).unwrap());
    let view = || text(&f.view_now(NAME, (80, 30)));
    for (label, value) in [("First", "alpha"), ("Second", "beta")] {
        assert!(view().contains("Other…"));
        f.tap(NAME, "choice-1");
        f.screen
            .lock()
            .unwrap()
            .active
            .as_mut()
            .unwrap()
            .live_revision += 1;
        f.key(NAME, "enter");
        let shown = view();
        assert!(
            shown.contains(&format!("{label} · Other")) && shown.contains("Type your answer"),
            "{shown}"
        );
        f.event(NAME, json!({"type":"submit","node":"answer","text":value}));
        assert!(f.actions.try_recv().is_err());
    }
    let review = view();
    assert!(
        review.contains("alpha") && review.contains("beta"),
        "{review}"
    );
    f.now.store(699, Ordering::SeqCst);
    f.key(NAME, "enter");
    assert!(f.actions.try_recv().is_err());
    f.now.store(700, Ordering::SeqCst);
    f.screen
        .lock()
        .unwrap()
        .active
        .as_mut()
        .unwrap()
        .live_revision += 1;
    f.key(NAME, "enter");
    assert!(f.actions.try_recv().is_err());
    view();
    f.now.store(1400, Ordering::SeqCst);
    f.key(NAME, "enter");
    assert!(matches!(
        f.actions.try_recv(),
        Ok(PluginAction::Decide { .. })
    ));
}
