use super::*;
fn other(name: &str, input: ProjectedToolInput) -> ProjectedToolCall {
    ProjectedToolCall {
        source_name: Some(whole(name)),
        ..call(Action::Other { input }, done(None))
    }
}

/// Catches a rounded number, a lost field, and two names that read alike hiding one of them.
#[test]
fn another_tool_keeps_its_name_and_its_input_as_recorded() {
    let number = |digits: &str| ProjectedInputValue::Number(digits.into());
    let (tool, _) = tool(other(
        "custom_probe",
        ProjectedToolInput::Value(ProjectedInputValue::Fields(vec![
            (plain("sequence"), number("9007199254740993")),
            (plain("wide"), number("123456789012345678901234567890")),
            (plain("exact"), number("0.10")),
            (plain("same"), number("1")),
            (plain("same\u{200b}"), number("2")),
        ])),
    ));
    assert_eq!(tool.name, "custom_probe");
    let shown: Vec<_> = ToolInput::of(&tool.state)
        .iter()
        .map(|(key, value)| (key.as_str(), adapter_api::js::js_string(value)))
        .collect();
    let expected = [
        ("sequence", "9007199254740993"),
        ("wide", "123456789012345678901234567890"),
        ("exact", "0.10"),
        ("same", "1"),
        ("same (2)", "2"),
    ];
    assert_eq!(shown, expected.map(|(key, value)| (key, value.to_owned())));
}

/// Catches an agent's name that would pick one of OpenCode's own tool views.
#[test]
fn an_agent_name_never_selects_an_opencode_tool() {
    for name in ["question", "Bash", "task", "todowrite", "DOOM_LOOP"] {
        let (tool, _) = tool(other(name, ProjectedToolInput::NotReported));
        assert_eq!(
            ToolKind::of_ignore_ascii_case(&tool.name),
            ToolKind::Other,
            "{name}"
        );
        assert_ne!(tool.name, "tool");
        let input = ToolInput::of(&tool.state);
        assert_eq!(input.get("name").str(), Some(name));
    }
    let (unnamed, _) = tool(other(" \u{1b}[0m", ProjectedToolInput::NotReported));
    assert_eq!(unnamed.name, "Agent action");
    let call = other("", ProjectedToolInput::NotReported);
    let parts = crate::tool_parts::tool_parts(
        &call,
        crate::tool_parts::CallTime {
            compact: true,
            ..Default::default()
        },
    );
    assert!(
        parts
            .iter()
            .any(|part| matches!(part,Part::Tool(tool) if tool.name=="Compacted"))
    );
}

/// Catches a shortened or left-out part that looks whole.
#[test]
fn shortened_and_omitted_parts_say_so() {
    let (_, lines) = tool(other(
        "probe",
        ProjectedToolInput::TooLarge { bytes: 70_000 },
    ));
    assert_eq!(lines, ["The input was too large to keep (70000 bytes)"]);
    let (shell, lines) = tool(call(
        Action::Shell {
            command: cut("cargo"),
            folder: None,
        },
        ItemState::Completed {
            output: Some(cut("start")),
            exit_code: None,
        },
    ));
    assert_eq!(
        completed(&shell),
        ["start\n[output cut; 9000 bytes in full]"]
    );
    assert_eq!(lines, ["The command was cut (9000 bytes in full)"]);
    let content = parts(vec![ProjectedItem::AssistantMessage {
        item_id: "m".into(),
        text: cut("words"),
    }]);
    let [Part::Text(text)] = content.as_slice() else {
        panic!("wrong parts: {content:?}")
    };
    assert_eq!(text.text, "words\n\n[text cut; 9000 bytes in full]");
    let mut named = other("probe", ProjectedToolInput::NotReported);
    (named.source_name, named.title) = (Some(cut("probe")), Some(cut("Look around")));
    let content = parts(vec![ProjectedItem::ToolCall(Box::new(named))]);
    let [Part::Text(_), Part::Tool(_), Part::Text(notes)] = content.as_slice() else {
        panic!("wrong parts: {content:?}")
    };
    for what in ["The tool's name", "The title"] {
        let note = format!("{what} was cut (9000 bytes in full)");
        assert!(notes.text.contains(&note), "{}", notes.text);
    }
}

/// Catches a title lost, or repeated beside a part that already shows it.
#[test]
fn a_title_is_a_line_above_only_when_the_part_does_not_show_it() {
    let titled = |title: &str| {
        let mut titled = call(shell(), done(None));
        titled.title = Some(whole(title));
        parts(vec![ProjectedItem::ToolCall(Box::new(titled))])
    };
    let content = titled("Run unit tests");
    assert!(
        matches!(content.as_slice(), [Part::Text(title), Part::Tool(_)] if title.text == "Run unit tests"),
        "{content:?}"
    );
    for repeated in ["cargo test", "`cargo test`", " "] {
        assert!(matches!(titled(repeated).as_slice(), [Part::Tool(_)]));
    }
}

#[test]
fn an_inactive_bash_call_has_only_the_real_command() {
    use crate::tool_parts::{CallTime, tool_parts};
    let mut bash = call(shell(), ItemState::Pending);
    bash.source_name = Some(whole("Bash"));
    bash.kind = agstui_projection::ToolKind::Execute;
    for label in ["Stopped", "Status unknown"] {
        let parts = tool_parts(
            &bash,
            CallTime {
                inactive: Some(label),
                ..Default::default()
            },
        );
        let json = json!(parts);
        let input = json[0]["state"]["input"].as_object().unwrap();
        assert_eq!(input["command"], "cargo test");
        assert!(!input.contains_key("command (2)"));
    }
}

#[test]
fn pending_on_an_intermediate_page_freezes_and_resumes_without_a_second_call() {
    use agstui_projection::ToolActivity;
    let (t, _) = crate::opencode_transport::tests::setup();
    let mut events = t.events.subscribe();
    let mut labels = crate::answer_labels::AnswerLabels::new("Agent");
    let message = ProjectedMessage {
        turn_id: Some("live".into()),
        identity: MessageIdentity::AssistantGroup {
            scope: HistoryScope::SavedHistory("h".into()),
            group_id: "g".into(),
        },
        stable_id: "saved:h:group:g".into(),
        position: DecimalPosition(5),
        estimated_bytes: 1,
        seen_at_ms: None,
        items: vec![ProjectedItem::ToolCall(Box::new(call(
            Action::NotReported,
            ItemState::Pending,
        )))],
    };
    let active = ToolActivity::Running {
        id: "live".into(),
        after: Some(DecimalPosition(3)),
    };
    let lost = ToolActivity::Lost {
        id: "live".into(),
        after: Some(DecimalPosition(3)),
    };
    labels.tools = lost.clone();
    assert_eq!(
        labels.message_row(&message, 42).unwrap()["content"][0]["state"]["error"]["message"],
        "Status unknown"
    );
    let retained = Default::default();
    let mut drain = || {
        let mut frames = String::new();
        while let Ok(bytes) = events.try_recv() {
            frames.push_str(std::str::from_utf8(&bytes).unwrap());
        }
        frames
    };
    labels
        .pending_rows
        .borrow_mut()
        .update_older(&t, "session", &lost, &active, &retained);
    let resumed = drain();
    assert!(resumed.contains("session.tool.called"), "{resumed}");
    assert!(!resumed.contains("session.tool.input.started"));
    labels
        .pending_rows
        .borrow_mut()
        .update_older(&t, "session", &active, &lost, &retained);
    assert!(drain().contains("Status unknown"));
    labels.pending_rows.borrow_mut().update_older(
        &t,
        "session",
        &lost,
        &ToolActivity::Idle,
        &retained,
    );
    assert!(drain().contains("Stopped"));
    labels.pending_rows.borrow_mut().update_older(
        &t,
        "session",
        &ToolActivity::Idle,
        &lost,
        &retained,
    );
    assert!(drain().is_empty());
}

#[test]
fn finished_read_retains_the_name_shown_while_running() {
    let mut request = other("Read", ProjectedToolInput::NotReported);
    request.title = Some(whole("Read File"));
    let mut pending = request.clone();
    pending.state = ItemState::Pending;
    let (live, _) = tool(pending);
    let (loaded, _) = tool(request);
    assert!(live.name.contains("Read File"));
    assert_eq!(loaded.name, live.name);
    assert_eq!(
        ToolKind::of_ignore_ascii_case(&loaded.name),
        ToolKind::Other
    );
}
