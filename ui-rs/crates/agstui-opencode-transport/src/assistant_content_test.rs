//! One item of every kind and state, read back through OpenCode's own message types and tool views.
use crate::transcript_rows::message_row;
use adapter_api::{
    generated::{
        SessionMessageAssistantContentItem as Part, SessionMessageAssistantTool as Tool,
        SessionMessageAssistantToolState as State, SessionMessageInfo, ToolContent,
    },
    tool::{
        ReadInput, SearchInput, ShellInput, SubagentInput, TodoInput, TodoStatus, ToolInput,
        ToolKind, WebFetchInput, WebSearchInput,
    },
};
use agentstudio_gateway_contract::session_read_wire::DecimalPosition;
use agstui_projection::{
    HistoryScope, MessageIdentity, ProjectedBoundedText, ProjectedChangeKind, ProjectedFileChange,
    ProjectedFileDiff, ProjectedFileLocation, ProjectedInputValue, ProjectedItem, ProjectedMessage,
    ProjectedPlanEntry, ProjectedToolAction as Action, ProjectedToolCall, ProjectedToolInput,
    ProjectedToolState as ItemState, SanitizedText, UnsupportedRole,
};
use serde_json::{Value, json};

fn plain(value: &str) -> SanitizedText {
    SanitizedText::sanitize(value)
}

fn whole(value: &str) -> ProjectedBoundedText {
    ProjectedBoundedText {
        text: plain(value),
        cut: false,
        full_bytes: None,
    }
}

fn cut(value: &str) -> ProjectedBoundedText {
    ProjectedBoundedText {
        text: plain(value),
        cut: true,
        full_bytes: Some(9000),
    }
}

fn call(action: Action, state: ItemState) -> ProjectedToolCall {
    ProjectedToolCall {
        item_id: "call-1".into(),
        source_name: Some(whole("AgentTool")),
        kind: serde_json::from_value(json!("other")).unwrap(),
        title: None,
        action,
        state,
        locations: vec![],
        omitted_locations: None,
    }
}

fn done(output: Option<&str>) -> ItemState {
    ItemState::Completed {
        output: output.map(whole),
        exit_code: None,
    }
}

fn shell() -> Action {
    Action::Shell {
        command: whole("cargo test"),
        folder: Some(whole("/work")),
    }
}

fn parts(items: Vec<ProjectedItem>) -> Vec<Part> {
    let message = ProjectedMessage {
        turn_id: None,
        identity: MessageIdentity::AssistantGroup {
            scope: HistoryScope::SavedHistory("h".into()),
            group_id: "g".into(),
        },
        stable_id: "saved:h:group:g".into(),
        position: DecimalPosition(1),
        estimated_bytes: 1,
        seen_at_ms: None,
        items,
    };
    let row = message_row(&message, 5).unwrap();
    match serde_json::from_value(row).unwrap() {
        SessionMessageInfo::Assistant(answer) => answer.content,
        other => panic!("not an answer: {other:?}"),
    }
}

/// The one tool part of a call, and the text lines drawn beside it.
fn tool(call: ProjectedToolCall) -> (Tool, Vec<String>) {
    let mut tools = Vec::new();
    let mut lines = Vec::new();
    for part in parts(vec![ProjectedItem::ToolCall(Box::new(call))]) {
        match part {
            Part::Tool(tool) => tools.push(tool),
            Part::Text(text) => lines.push(text.text),
            other => panic!("unexpected part {other:?}"),
        }
    }
    assert_eq!(tools.len(), 1);
    (tools.remove(0), lines)
}

fn output(content: &[ToolContent]) -> Vec<&str> {
    content
        .iter()
        .map(|item| match item {
            ToolContent::Text(text) => text.text.as_str(),
            other => panic!("unexpected content {other:?}"),
        })
        .collect()
}

fn completed(tool: &Tool) -> Vec<&str> {
    match &tool.state {
        State::Completed(state) => output(&state.content),
        other => panic!("not completed: {other:?}"),
    }
}

fn files(tool: &Tool) -> Vec<Value> {
    match &tool.state {
        State::Completed(state) => state.metadata.as_ref().unwrap()["files"]
            .as_array()
            .unwrap()
            .clone(),
        other => panic!("not completed: {other:?}"),
    }
}

/// Catches parts merged into one text, or drawn out of the order they happened in.
#[test]
fn an_answer_keeps_each_item_as_its_own_part_in_place_order() {
    let text = |value: &str| ProjectedItem::AssistantMessage {
        item_id: value.into(),
        text: whole(value),
    };
    let content = parts(vec![
        ProjectedItem::AssistantThinking {
            item_id: "t".into(),
            text: whole("thought"),
        },
        text("before"),
        ProjectedItem::ToolCall(Box::new(call(shell(), done(Some("ok"))))),
        ProjectedItem::Unsupported {
            item_id: "x".into(),
            role: UnsupportedRole::Assistant,
            source_kind: plain("future_card"),
            text: Some(plain("its words")),
        },
        text("after"),
    ]);
    let [
        Part::Reasoning(thought),
        Part::Text(before),
        Part::Tool(tool),
        Part::Text(future),
        Part::Text(after),
    ] = content.as_slice()
    else {
        panic!("wrong parts: {content:?}")
    };
    assert_eq!(thought.text, "thought");
    assert_eq!(before.text, "before");
    assert_eq!(tool.id, "call-1");
    assert_eq!(future.text, "Unsupported item (future_card)\nits words");
    assert_eq!(after.text, "after");
}

/// Catches a lost command, folder, output or exit code.
#[test]
fn a_shell_call_carries_its_command_folder_output_and_exit_code() {
    let (tool, lines) = tool(call(
        shell(),
        ItemState::Completed {
            output: Some(whole("14 passed")),
            exit_code: Some(0),
        },
    ));
    assert_eq!(ToolKind::of(&tool.name), ToolKind::Shell);
    let input = ShellInput(ToolInput::of(&tool.state));
    assert_eq!(input.command().str(), Some("cargo test"));
    assert_eq!(input.workdir().str(), Some("/work"));
    assert_eq!(completed(&tool), ["14 passed", "Exit code 0"]);
    let State::Completed(state) = &tool.state else {
        panic!("not completed")
    };
    assert_eq!(state.metadata.as_ref().unwrap()["exit"], 0);
    assert!(lines.is_empty(), "{lines:?}");
}

/// Catches a wrong state, a failure without its reason, and empty content, which OpenCode refuses.
#[test]
fn every_reported_state_becomes_the_matching_opencode_state() {
    let state = |state| tool(call(shell(), state)).0.state;
    assert!(matches!(state(ItemState::Pending), State::Streaming(_)));
    assert!(matches!(
        state(ItemState::Running {
            output_so_far: None
        }),
        State::Running(_)
    ));
    for output in [None, Some("  \n")] {
        let (silent, _) = tool(call(shell(), done(output)));
        assert_eq!(completed(&silent), ["no output reported"]);
    }
    for (reported, message, content) in [
        (
            ItemState::Failed {
                output: Some(whole("log")),
                exit_code: Some(7),
                message: Some(whole("broke")),
            },
            "broke",
            vec!["log", "Exit code 7"],
        ),
        (
            ItemState::Failed {
                output: None,
                exit_code: Some(7),
                message: None,
            },
            "Exit code 7",
            vec![],
        ),
        (
            ItemState::Failed {
                output: None,
                exit_code: None,
                message: None,
            },
            "Failed; no reason reported",
            vec![],
        ),
        (
            ItemState::Declined {
                message: Some(whole("not here")),
            },
            "Declined: not here",
            vec![],
        ),
        (
            ItemState::Declined { message: None },
            "Declined; no reason reported",
            vec![],
        ),
    ] {
        let State::Error(error) = state(reported) else {
            panic!("not an error")
        };
        assert_eq!(error.error.message, message);
        assert_eq!(
            output(error.content.as_deref().unwrap_or_default()),
            content
        );
    }
}

/// Catches files split over parts, a wrong type or count, a lost diff, and a missing diff left unsaid.
#[test]
fn a_file_change_is_one_patch_part_that_lists_every_file() {
    let change = |path: &str, kind, diff| ProjectedFileChange {
        path: whole(path),
        kind,
        diff,
    };
    let patch = "@@ -1 +1 @@\n-const v = 1;\n+const v = 2;\n";
    let (tool, lines) = tool(call(
        Action::FileChange {
            changes: vec![
                change(
                    "a.ts",
                    ProjectedChangeKind::Changed,
                    ProjectedFileDiff::UnifiedPatch {
                        patch: plain(patch),
                    },
                ),
                change(
                    "b.ts",
                    ProjectedChangeKind::Added,
                    ProjectedFileDiff::Texts {
                        old: None,
                        new: plain("one\ntwo\n"),
                    },
                ),
                change(
                    "c.ts",
                    ProjectedChangeKind::Removed,
                    ProjectedFileDiff::NotReported,
                ),
                change(
                    "d.ts",
                    ProjectedChangeKind::Moved {
                        from: plain("old.ts"),
                    },
                    ProjectedFileDiff::Cut { bytes: 70_000 },
                ),
            ],
            omitted_changes: Some(3),
        },
        done(None),
    ));
    assert_eq!(ToolKind::of(&tool.name), ToolKind::Patch);
    let files = files(&tool);
    assert_eq!(
        files[0],
        json!({"type":"update","relativePath":"a.ts","filePath":"a.ts","patch":patch,"additions":1,"deletions":1})
    );
    assert_eq!(
        files[1],
        json!({"type":"add","relativePath":"b.ts","filePath":"b.ts",
            "patch":"@@ -0,0 +1,2 @@\n+one\n+two\n","additions":2,"deletions":0})
    );
    assert_eq!(
        files[2],
        json!({"type":"delete","relativePath":"c.ts","filePath":"c.ts","patch":"","additions":0,"deletions":0})
    );
    assert_eq!(
        files[3],
        json!({"type":"move","relativePath":"d.ts","filePath":"old.ts","movePath":"d.ts","patch":"","additions":0,"deletions":0})
    );
    let shown = lines.join("\n");
    for said in [
        "`c.ts`: the diff was not reported",
        "`d.ts`: moved from `old.ts`",
        "`d.ts`: the diff was cut (70000 bytes in full)",
        "3 more changed files are not listed",
    ] {
        assert!(shown.contains(said), "{said} not in {shown}");
    }
}

/// Catches an unapplied change drawn as patched files, which would also hide its reason.
#[test]
fn a_change_that_did_not_finish_lists_its_files_without_drawing_them_as_patched() {
    let action = Action::FileChange {
        changes: ["a.ts", "b.ts"]
            .map(|path| ProjectedFileChange {
                path: whole(path),
                kind: ProjectedChangeKind::Changed,
                diff: ProjectedFileDiff::NotReported,
            })
            .into(),
        omitted_changes: None,
    };
    let (tool, lines) = tool(call(
        action,
        ItemState::Declined {
            message: Some(whole("no")),
        },
    ));
    let State::Error(state) = &tool.state else {
        panic!("not an error")
    };
    assert_eq!(state.metadata, None);
    assert_eq!(lines, ["Files: `a.ts`, `b.ts`"]);
}

/// Catches a wrong tool name or input key for the calls OpenCode draws as one line.
#[test]
fn reads_searches_and_fetches_use_opencode_names_and_keys() {
    let (read, _) = tool(call(
        Action::FileRead {
            path: plain("README.md"),
            first_line: Some(14),
            line_count: Some(3),
        },
        done(None),
    ));
    assert_eq!(ToolKind::of(&read.name), ToolKind::Read);
    let input = ToolInput::of(&read.state);
    assert_eq!(input.path().str(), Some("README.md"));
    assert_eq!(ReadInput(input).offset().value(), Some(&json!(14)));
    assert_eq!(ReadInput(input).limit().value(), Some(&json!(3)));

    let search = |over: &str| {
        let mut search = call(
            Action::Search {
                query: plain("needle"),
                over: serde_json::from_value(json!(over)).unwrap(),
            },
            done(None),
        );
        search.locations = vec![ProjectedFileLocation {
            path: whole("src"),
            line: None,
        }];
        tool(search).0
    };
    let grep = search("fileContents");
    assert_eq!(ToolKind::of(&grep.name), ToolKind::Grep);
    let input = ToolInput::of(&grep.state);
    assert_eq!(SearchInput(input).pattern().str(), Some("needle"));
    assert_eq!(input.path().str(), Some("src"));
    let glob = search("fileNames");
    assert_eq!(ToolKind::of(&glob.name), ToolKind::Glob);
    let input = ToolInput::of(&glob.state);
    assert_eq!(SearchInput(input).pattern().str(), Some("needle"));
    let web = search("web");
    assert_eq!(ToolKind::of(&web.name), ToolKind::WebSearch);
    let input = WebSearchInput(ToolInput::of(&web.state));
    assert_eq!(input.query().str(), Some("needle"));

    let (fetch, _) = tool(call(
        Action::Fetch {
            url: plain("https://example.org"),
        },
        done(None),
    ));
    assert_eq!(ToolKind::of(&fetch.name), ToolKind::WebFetch);
    let input = WebFetchInput(ToolInput::of(&fetch.state));
    assert_eq!(input.url().str(), Some("https://example.org"));
}

/// Catches a lost description, child or result, and a finished row that still reads as starting.
#[test]
fn a_sub_agent_shows_its_description_child_and_result() {
    let sub_agent = |description: Option<&str>, child: Option<&str>| {
        tool(call(
            Action::SubAgent {
                description: description.map(plain),
                child_session_id: child.map(str::to_owned),
            },
            done(Some("limits match")),
        ))
    };
    let (known, lines) = sub_agent(Some("Audit frames"), Some("ses_child"));
    assert_eq!(ToolKind::of(&known.name), ToolKind::Subagent);
    let input = SubagentInput(ToolInput::of(&known.state));
    assert_eq!(input.description().str(), Some("Audit frames"));
    let State::Completed(state) = &known.state else {
        panic!("not completed")
    };
    assert_eq!(state.metadata.as_ref().unwrap()["sessionID"], "ses_child");
    assert_eq!(lines, ["Sub-agent output:\nlimits match"]);
    let (unknown, _) = sub_agent(None, None);
    let input = SubagentInput(ToolInput::of(&unknown.state));
    assert_eq!(input.description().str(), Some("no description reported"));
    let State::Completed(state) = &unknown.state else {
        panic!("not completed")
    };
    assert_eq!(state.metadata, None);
}

/// Catches plan states flattened to words.
#[test]
fn a_plan_is_a_completed_todo_part_with_each_entry_state() {
    let entry = |text: &str, state: &str| ProjectedPlanEntry {
        text: plain(text),
        state: serde_json::from_value(json!(state)).unwrap(),
        priority: None,
    };
    let content = parts(vec![ProjectedItem::Plan {
        item_id: "plan".into(),
        entries: vec![
            entry("a", "completed"),
            entry("b", "inProgress"),
            entry("c", "pending"),
        ],
    }]);
    let [Part::Tool(tool)] = content.as_slice() else {
        panic!("wrong parts: {content:?}")
    };
    assert_eq!(ToolKind::of(&tool.name), ToolKind::Todo);
    assert!(!completed(tool).is_empty());
    let shown: Vec<_> = TodoInput(ToolInput::of(&tool.state))
        .items()
        .into_iter()
        .map(|todo| (todo.content, todo.status))
        .collect();
    assert_eq!(
        shown,
        [
            ("a".to_owned(), TodoStatus::Completed),
            ("b".to_owned(), TodoStatus::InProgress),
            ("c".to_owned(), TodoStatus::Pending),
        ]
    );
}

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
