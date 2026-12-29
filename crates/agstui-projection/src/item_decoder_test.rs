use super::DecodedItem;
use crate::{
    HistoryScope, MessageIdentity, ProjectedItem, ProjectedToolAction, ProjectedToolState,
    ProjectionLimits, PublishError, UnsupportedRole, fixtures::*,
};
use agentstudio_gateway_contract::session_read_wire::{
    DecimalPosition, MessageGroup, SessionPosition,
};
use serde_json::json;
use switchboard_session_payloads::{PlanEntryPriority, PlanEntryState, UsageAmount};

#[test]
fn projects_user_text_metadata_and_large_body_reference() {
    let raw = item(
        1,
        json!({"kind":"user","body":{"kind":"message","text":{"text":"hi\r","cut":true,"fullBytes":"500"},
        "sender":"a\u{202e}","displayAlias":"b\x1b[31m",
        "bodyRef":{"blobId":"01234567-1234-789a-8abc-0123456789ab","mediaType":"text/plain","name":"x\r","fullBytes":"500","sha256Hex":"a".repeat(64),"partOrder":1}}}),
    );
    let decoded = DecodedItem::decode(&raw).unwrap();
    let ProjectedItem::UserMessage {
        text,
        sender,
        display_alias,
        body_ref,
        ..
    } = decoded.item
    else {
        panic!("missing user")
    };
    assert_eq!(text.text.as_str(), "hi");
    assert!(text.cut);
    assert_eq!(text.full_bytes, Some(500));
    assert_eq!(sender.as_str(), "a");
    assert_eq!(display_alias.unwrap().as_str(), "b");
    let reference = body_ref.unwrap();
    assert_eq!(reference.name, "x");
    assert_eq!(reference.full_bytes.get(), 500);
    assert_eq!(
        reference.blob_id.as_str(),
        "01234567-1234-789a-8abc-0123456789ab"
    );
}

#[test]
fn assistant_group_keeps_first_actual_order_plan_tool_and_usage() {
    let dirty = "yes\x1b[0m";
    let group = MessageGroup {
        items: vec![
            assistant(9, 4, json!({"kind":"thinking","text":bounded(dirty)})),
            assistant(10, 4, json!({"kind":"message","text":bounded(dirty)})),
            tool(11, 4, dirty),
            assistant(
                12,
                4,
                json!({"kind":"plan","entries":[{"text":dirty,"state":"inProgress","priority":"high"}]}),
            ),
            usage(13),
        ],
    };
    let bytes = group.items.iter().map(|i| i.byte_len()).sum::<usize>();
    let projection = loaded(ProjectionLimits::default(), page(9, vec![group]));
    let message = &projection.messages()[0];
    assert_eq!(message.estimated_bytes, bytes);
    assert_eq!(message.position, DecimalPosition(9));
    assert_eq!(message.stable_id, "saved:h:group:g4");
    assert_eq!(
        message.identity,
        MessageIdentity::AssistantGroup {
            scope: HistoryScope::SavedHistory("h".into()),
            group_id: "g4".into()
        }
    );
    let [
        ProjectedItem::AssistantThinking { text: thought, .. },
        ProjectedItem::AssistantMessage { text, .. },
        ProjectedItem::ToolCall(call),
        ProjectedItem::Plan { entries, .. },
        ProjectedItem::Usage { readings, .. },
    ] = message.items.as_slice()
    else {
        panic!("wrong group {message:?}")
    };
    assert_eq!(thought.text.as_str(), "yes");
    assert_eq!(text.text.as_str(), "yes");
    assert_eq!(entries[0].text.as_str(), "yes");
    assert_eq!(entries[0].state, PlanEntryState::InProgress);
    assert_eq!(entries[0].priority, Some(PlanEntryPriority::High));
    let [reading] = readings.as_slice() else {
        panic!("expected one typed reading")
    };
    assert!(matches!(&reading.amount,UsageAmount::Count{value,..} if value.get()==420));
    assert_eq!(call.omitted_locations, Some(5));
    assert_eq!(call.locations[0].line, Some(3));
    assert_eq!(call.locations[0].path.text.as_str(), "yes");
    assert!(
        matches!(&call.action,ProjectedToolAction::Shell{command,folder:Some(folder)} if command.text.as_str()=="yes" && folder.text.as_str()=="yes")
    );
    assert!(
        matches!(&call.state,ProjectedToolState::Failed{exit_code:Some(7),message:Some(msg),output:Some(out)} if msg.text.as_str()=="yes" && out.text.as_str()=="yes")
    );
}

#[test]
fn session_and_supported_other_variants_preserve_their_roles() {
    let mut input = page(
        1,
        vec![
            single(session(1, json!({"kind":"notice","text":"a\r"}))),
            single(session(
                2,
                json!({"kind":"settingChange","text":"b\u{061c}"}),
            )),
            single(session(
                3,
                json!({"kind":"oversizedNotice","originalKind":"c\0","fullBytes":"9007199254740993"}),
            )),
            single(session(
                4,
                json!({"kind":"other","sourceKind":"d\r","text":"e\r"}),
            )),
            single(assistant(5, 5, json!({"kind":"other","sourceKind":"f\r"}))),
            single(usage(6)),
        ],
    );
    input.as_of = SessionPosition::InMemoryRun {
        router_run_id: "h".into(),
        event: DecimalPosition(8),
    };
    let projection = loaded(ProjectionLimits::default(), input);
    let messages = projection.messages();
    assert_eq!(messages[0].stable_id, "run:h:item:i1");
    assert!(
        matches!(&messages[0].items[0],ProjectedItem::SessionNotice{text,..} if text.as_str()=="a")
    );
    assert!(
        matches!(&messages[1].items[0],ProjectedItem::SettingChange{text,..} if text.as_str()=="b")
    );
    assert!(
        matches!(&messages[2].items[0],ProjectedItem::OversizedNotice{original_kind,full_bytes:9007199254740993,..} if original_kind.as_str()=="c")
    );
    assert!(
        matches!(&messages[3].items[0],ProjectedItem::Unsupported{source_kind,role:UnsupportedRole::Session,text:Some(text),..} if source_kind.as_str()=="d" && text.as_str()=="e")
    );
    assert!(
        matches!(&messages[4].items[0],ProjectedItem::Unsupported{source_kind,role:UnsupportedRole::Assistant,text:None,..} if source_kind.as_str()=="f")
    );
    assert_eq!(messages[5].stable_id, "run:h:item:i6");
}
#[test]
fn future_data_degrades_only_the_unreadable_item() {
    let mut changed: serde_json::Value = serde_json::from_str(user(2, "ok").as_str()).unwrap();
    changed["future"] = json!(true);
    let future = assistant(4, 3, json!({"kind":"future\r"}));
    let group = MessageGroup {
        items: vec![
            assistant(3, 3, json!({"kind":"message","text":bounded("ok")})),
            future,
        ],
    };
    let projection = loaded(
        ProjectionLimits::default(),
        page(
            1,
            vec![
                single(user(1, "ok")),
                single(raw(changed)),
                group,
                single(item(5, json!({"kind":"alien\r"}))),
                single(user(6, "ok")),
            ],
        ),
    );
    let messages = projection.messages();
    for index in [0, 4] {
        assert!(matches!(
            messages[index].items[0],
            ProjectedItem::UserMessage { .. }
        ));
    }
    assert_eq!(messages[1].stable_id, "saved:h:item:i2");
    assert_eq!(messages[2].stable_id, "saved:h:group:g3");
    assert!(matches!(
        messages[2].items[0],
        ProjectedItem::AssistantMessage { .. }
    ));
    for (item, kind, subkind) in [
        (&messages[1].items[0], "user", "message"),
        (&messages[2].items[1], "assistant", "future"),
        (&messages[3].items[0], "alien", "alien"),
    ] {
        assert!(
            matches!(item,ProjectedItem::Unsupported{role:UnsupportedRole::Unknown(role),source_kind,text:None,..} if role.as_str()==kind && source_kind.as_str()==subkind)
        );
    }
}

#[test]
fn structural_and_ordering_errors_are_atomic() {
    let mut projection = loaded(ProjectionLimits::default(), users(10, 11));
    let (ticket, _) = projection.refresh_newest();
    let before = format!("{projection:?}");
    let thought = json!({"kind":"thinking","text":bounded("hi")});
    for groups in [
        vec![single(raw(json!({})))],
        vec![single(item(1, json!({"kind":"assistant"})))],
        vec![single(raw(
            json!({"order":"01","id":"x","body":{"kind":"user"}}),
        ))],
        vec![single(raw(
            json!({"order":"1","id":"","body":{"kind":"user"}}),
        ))],
        vec![single(item(1, json!({})))],
        vec![MessageGroup { items: vec![] }],
        vec![MessageGroup {
            items: vec![
                assistant(2, 1, thought.clone()),
                assistant(1, 1, thought.clone()),
            ],
        }],
        vec![MessageGroup {
            items: vec![assistant(1, 1, thought.clone()), assistant(2, 2, thought)],
        }],
        vec![single(user(2, "a")), single(user(1, "b"))],
        vec![single(user(1, "a")), single(user(1, "b"))],
    ] {
        assert!(matches!(
            projection.publish(ticket.clone(), reply(page(1, groups))),
            Err(PublishError::InvalidPage(_))
        ));
        assert_eq!(format!("{projection:?}"), before);
    }
}

#[test]
fn every_tool_action_and_state_sanitizes_display_fields_and_preserves_metadata() {
    use crate::{
        ProjectedBoundedText, ProjectedChangeKind, ProjectedFileChange, ProjectedFileDiff,
        ProjectedInputValue, ProjectedToolInput, SanitizedText,
    };
    use switchboard_session_payloads::SearchOver;
    let dirty = |label: &str| {
        format!("\x1b[31m\x1b]8;;https://example.invalid\x07{label}\u{202e}\x1b]8;;\x1b\\\x1b[0m")
    };
    let cut = |label: &str| json!({"text":dirty(label),"cut":true,"fullBytes":"1000"});
    let plain = SanitizedText::sanitize;
    let kept = |label: &str| ProjectedBoundedText {
        text: plain(label),
        cut: true,
        full_bytes: Some(1000),
    };
    let change = |path: &str, kind, diff| ProjectedFileChange {
        path: kept(path),
        kind,
        diff,
    };
    let actions = [
        (
            json!({"kind":"notReported"}),
            ProjectedToolAction::NotReported,
        ),
        (
            json!({"kind":"shell","command":cut("command"),"folder":cut("folder")}),
            ProjectedToolAction::Shell {
                command: kept("command"),
                folder: Some(kept("folder")),
            },
        ),
        (
            json!({"kind":"fileChange","changes":[
            {"path":cut("a"),"change":{"kind":"added"},"diff":{"kind":"texts","new":dirty("new")}},
            {"path":cut("b"),"change":{"kind":"changed"},"diff":{"kind":"texts","old":dirty("old"),"new":dirty("new")}},
            {"path":cut("c"),"change":{"kind":"removed"},"diff":{"kind":"cut","bytes":"9007199254740993"}},
            {"path":cut("d"),"change":{"kind":"moved","from":dirty("e")},"diff":{"kind":"unifiedPatch","patch":dirty("patch")}},
            {"path":cut("f"),"change":{"kind":"changed"}}],"omittedChanges":"19"}),
            ProjectedToolAction::FileChange {
                changes: vec![
                    change(
                        "a",
                        ProjectedChangeKind::Added,
                        ProjectedFileDiff::Texts {
                            old: None,
                            new: plain("new"),
                        },
                    ),
                    change(
                        "b",
                        ProjectedChangeKind::Changed,
                        ProjectedFileDiff::Texts {
                            old: Some(plain("old")),
                            new: plain("new"),
                        },
                    ),
                    change(
                        "c",
                        ProjectedChangeKind::Removed,
                        ProjectedFileDiff::Cut {
                            bytes: 9007199254740993,
                        },
                    ),
                    change(
                        "d",
                        ProjectedChangeKind::Moved { from: plain("e") },
                        ProjectedFileDiff::UnifiedPatch {
                            patch: plain("patch"),
                        },
                    ),
                    change(
                        "f",
                        ProjectedChangeKind::Changed,
                        ProjectedFileDiff::NotReported,
                    ),
                ],
                omitted_changes: Some(19),
            },
        ),
        (
            json!({"kind":"fileRead","path":dirty("read"),"lines":{"firstLine":14,"lineCount":3}}),
            ProjectedToolAction::FileRead {
                path: plain("read"),
                first_line: Some(14),
                line_count: Some(3),
            },
        ),
        (
            json!({"kind":"search","query":dirty("query"),"over":"fileContents"}),
            ProjectedToolAction::Search {
                query: plain("query"),
                over: SearchOver::FileContents,
            },
        ),
        (
            json!({"kind":"fetch","url":dirty("https://example.org")}),
            ProjectedToolAction::Fetch {
                url: plain("https://example.org"),
            },
        ),
        (
            json!({"kind":"subAgent","description":dirty("child"),"child":{"machineId":"01234567-1234-789a-8abc-0123456789ab","sessionId":"child-id"}}),
            ProjectedToolAction::SubAgent {
                description: Some(plain("child")),
                child_session_id: Some("child-id".into()),
            },
        ),
        (
            json!({"kind":"other","input":{"kind":"notReported"}}),
            ProjectedToolAction::Other {
                input: ProjectedToolInput::NotReported,
            },
        ),
        (
            json!({"kind":"other","input":{"kind":"tooLarge","bytes":"9007199254740993"}}),
            ProjectedToolAction::Other {
                input: ProjectedToolInput::TooLarge {
                    bytes: 9007199254740993,
                },
            },
        ),
        (
            json!({"kind":"other","input":{"kind":"value","value":{"field":dirty("value")}}}),
            ProjectedToolAction::Other {
                input: ProjectedToolInput::Value(ProjectedInputValue::Fields(vec![(
                    plain("field"),
                    ProjectedInputValue::Text(plain("value")),
                )])),
            },
        ),
    ];
    let states = [
        (json!({"kind":"pending"}), ProjectedToolState::Pending),
        (
            json!({"kind":"running","outputSoFar":cut("partial")}),
            ProjectedToolState::Running {
                output_so_far: Some(kept("partial")),
            },
        ),
        (
            json!({"kind":"completed","output":cut("done"),"exitCode":-4}),
            ProjectedToolState::Completed {
                output: Some(kept("done")),
                exit_code: Some(-4),
            },
        ),
        (
            json!({"kind":"failed","output":cut("log"),"message":cut("error"),"exitCode":12}),
            ProjectedToolState::Failed {
                output: Some(kept("log")),
                message: Some(kept("error")),
                exit_code: Some(12),
            },
        ),
        (
            json!({"kind":"declined","message":cut("declined")}),
            ProjectedToolState::Declined {
                message: Some(kept("declined")),
            },
        ),
    ];
    for (action, expected_action) in actions {
        for (state, expected_state) in &states {
            let raw = assistant(
                11,
                10,
                json!({"kind":"toolCall","call":{
                    "kind":"other","action":action,"state":state,"sourceName":cut("source"),"title":cut("title"),
                    "locations":[{"path":cut("location"),"line":2}],"omittedLocations":"7"
                }}),
            );
            let ProjectedItem::ToolCall(call) = DecodedItem::decode(&raw).unwrap().item else {
                panic!("tool fell back for {action} / {state}")
            };
            assert_eq!(call.action, expected_action);
            assert_eq!(&call.state, expected_state);
            assert_eq!(call.source_name, Some(kept("source")));
            assert_eq!(call.title, Some(kept("title")));
            assert_eq!(call.locations[0].path, kept("location"));
            assert_eq!(call.locations[0].line, Some(2));
            assert_eq!(call.omitted_locations, Some(7));
        }
    }
}

#[test]
fn message_seen_span_covers_every_item_and_tolerates_future_times() {
    use crate::SeenSpan;
    let at = |order: u64, ms: serde_json::Value, body| {
        raw(
            json!({"id":format!("i{order}"),"order":order.to_string(),"firstSeenAtMs":ms,"body":body}),
        )
    };
    let answer = || {
        json!({"kind":"assistant","group":{"id":"g2","order":"2"},
        "body":{"kind":"message","text":bounded("ok")}})
    };
    let group = MessageGroup {
        items: vec![
            at(2, json!(3_000), answer()),
            at(3, json!(1_000), answer()),
            at(4, json!(2_000), answer()),
        ],
    };
    let future = at(6, json!("not a time"), json!({"kind":"alien"}));
    let dated_future = at(7, json!(5_000), json!({"kind":"alien"}));
    let mut projection = loaded(
        ProjectionLimits::default(),
        page(2, vec![group, single(future), single(dated_future)]),
    );
    let spans: Vec<_> = projection.messages().iter().map(|m| m.seen_at_ms).collect();
    assert_eq!(
        spans,
        [
            Some(SeenSpan {
                earliest: 1_000,
                latest: 3_000
            }),
            None,
            Some(SeenSpan {
                earliest: 5_000,
                latest: 5_000
            }),
        ]
    );
    // A later live item in the same answer widens only its own message.
    projection
        .apply_observation(1, live(at(5, json!(9_000), answer())))
        .unwrap();
    assert_eq!(
        projection.messages()[0].seen_at_ms,
        Some(SeenSpan {
            earliest: 1_000,
            latest: 9_000
        })
    );
}

#[test]
fn recorded_claude_usage_is_metadata_even_if_unreadable() {
    let items: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../tests/fixtures/claude-usage.json")).unwrap();
    for mut item in items {
        for text in [
            item["body"]["body"]["text"].clone(),
            json!("bad data"),
            json!(null),
        ] {
            item["body"]["body"]["text"] = text;
            let decoded = DecodedItem::decode(&raw(item.clone())).unwrap();
            assert!(
                matches!(decoded.item, ProjectedItem::Usage { .. }),
                "{decoded:?}"
            );
            assert!(decoded.usage);
        }
    }
}

#[test]
fn last_claude_usage_wins_per_turn_without_rounding_cost() {
    let items: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../tests/fixtures/claude-usage.json")).unwrap();
    let groups = items.into_iter().map(|item| single(raw(item))).collect();
    let projection = loaded(ProjectionLimits::default(), page(84, groups));
    let [context, cost] = projection.context_usage("first").unwrap() else {
        panic!("missing cost")
    };
    assert!(
        matches!(&context.amount, UsageAmount::Count{value,capacity:Some(size)} if value.get()==27286 && size.get()==1000000)
    );
    assert!(
        matches!(&cost.amount, UsageAmount::Money{amount,currency} if amount.as_str()=="0.007370179999999999" && currency.as_str()=="USD")
    );
    let [context] = projection.context_usage("second").unwrap() else {
        panic!("cost leaked across turns")
    };
    assert!(matches!(&context.amount,UsageAmount::Count{value,..} if value.get()==6116));
    assert!(projection.context_usage("absent").is_none());
}
