//! A tool call as the OpenCode tool part its action stands for. The action picks the tool, never
//! the agent's own name for it. What OpenCode's view of that tool can't draw is a line beside it.
use crate::{
    patch_files::{PatchChange, patch_change},
    plain_rows::text_part,
};
use adapter_api::{
    generated::{
        SessionMessageAssistantContentItem as Part, SessionMessageAssistantTool,
        SessionMessageAssistantToolState as PartState, SessionMessageAssistantToolTime,
        SessionMessageToolStateCompleted, SessionMessageToolStateError,
        SessionMessageToolStateRunning, SessionMessageToolStateStreaming, SessionStructuredError,
        ToolContent, ToolTextContent,
    },
    tool::ToolKind,
};
use agstui_projection::{
    PlanEntryState, ProjectedBoundedText, ProjectedInputValue, ProjectedPlanEntry,
    ProjectedToolAction as Action, ProjectedToolCall, ProjectedToolInput,
    ProjectedToolState as State, SearchOver,
};
use serde_json::{Map, Number, Value, json};

/// The answer's times. The Router reports none for a single call.
#[derive(Clone, Copy, Default)]
pub(crate) struct CallTime {
    pub inactive: Option<&'static str>,
    pub compact: bool,
    pub created: f64,
    pub completed: f64,
}

/// Generic label when the agent gives no usable name.
const UNNAMED_TOOL: &str = "Agent action";
const NO_OUTPUT: &str = "no output reported";

type Fields = Vec<(String, Value)>;

/// What a call's action gives its part, before its state is known.
struct Call {
    name: String,
    input: Fields,
    metadata: Fields,
    /// Words the part draws, so that a title which repeats them is left out.
    shown: Vec<String>,
    /// Lines under the part.
    notes: Vec<String>,
}

impl Call {
    fn new(name: &str, input: Fields) -> Self {
        Self {
            name: name.to_owned(),
            input,
            metadata: vec![],
            shown: vec![],
            notes: vec![],
        }
    }
}

fn field(key: &str, value: impl Into<Value>) -> (String, Value) {
    (key.to_owned(), value.into())
}

fn cut_note(what: &str, text: &ProjectedBoundedText) -> Option<String> {
    let bytes = text.full_bytes.filter(|_| text.cut)?;
    Some(format!("{what} was cut ({bytes} bytes in full)"))
}

pub(crate) fn tool_parts(call: &ProjectedToolCall, time: CallTime) -> Vec<Part> {
    let mut drawn = drawn_call(call);
    if let State::Completed { output, .. }
    | State::Failed { output, .. }
    | State::Running {
        output_so_far: output,
    } = &call.state
        && matches!(call.action, Action::SubAgent { .. })
        && let Some(output) = output
            .as_ref()
            .and_then(|text| displayed_output(text, !matches!(call.state, State::Running { .. })))
    {
        drawn.notes.push(format!("Sub-agent output:\n{output}"));
    }
    let title = title_line(call, &drawn.shown);
    if title.is_some() {
        drawn.notes.extend(
            call.title
                .as_ref()
                .and_then(|title| cut_note("The title", title)),
        );
    }
    // The store fixes a tool's view on first sight. The typed execute
    // call uses the shell's running line for its label until the command
    // arrives. This is display input only, never a command submission.
    let waiting_shell = matches!(call.state, State::Pending | State::Running { .. })
        && call.kind == agstui_projection::ToolKind::Execute
        && call
            .source_name
            .as_ref()
            .is_some_and(|name| name.text.as_str() == "Bash")
        && (matches!(call.action, Action::Shell { .. })
            || (drawn.input.is_empty()
                && matches!(call.action, Action::NotReported | Action::Other { .. })));
    if time.compact && drawn.name == UNNAMED_TOOL && matches!(call.state, State::Completed { .. }) {
        drawn.name = "Compacted".into();
    }
    if waiting_shell && time.inactive.is_some() && drawn.input.is_empty() {
        drawn.input.push(field(
            "command",
            std::mem::replace(&mut drawn.name, "shell".into()),
        ));
    }
    let state = if let Some(label) = time.inactive
        && matches!(call.state, State::Pending | State::Running { .. })
    {
        let content = match &call.state {
            State::Running {
                output_so_far: Some(output),
            } => reported(output).map(|text| vec![text_content(text)]),
            _ => None,
        };
        PartState::Error(SessionMessageToolStateError {
            input: unique_names(drawn.input).into_iter().collect(),
            content,
            error: SessionStructuredError {
                r#type: "tool.execution".into(),
                message: label.into(),
                ..Default::default()
            },
            ..Default::default()
        })
    } else if waiting_shell {
        let label = if let Action::Shell { command, .. } = &call.action {
            // A second opening of this very item carries the command.
            // Preserve spaces inside quotes and mark a shortened preview.
            let mut chars = command
                .text
                .as_str()
                .chars()
                .map(|ch| if ch.is_whitespace() { ' ' } else { ch });
            let mut line: String = chars.by_ref().take(35).collect();
            if command.cut || chars.next().is_some() {
                line.push('…');
            }
            line
        } else {
            std::mem::replace(&mut drawn.name, "shell".into())
        };
        PartState::Running(SessionMessageToolStateRunning {
            input: [field("command", label)].into_iter().collect(),
            ..Default::default()
        })
    } else {
        part_state(&call.state, drawn.input, drawn.metadata)
    };
    let part = tool_part(&call.item_id, drawn.name, state, time);
    title
        .map(text_part)
        .into_iter()
        .chain([part])
        .chain((!drawn.notes.is_empty()).then(|| text_part(drawn.notes.join("\n\n"))))
        .collect()
}

/// The title, unless the part's own row says the same.
fn title_line(call: &ProjectedToolCall, shown: &[String]) -> Option<String> {
    let title = call.title.as_ref()?.text.as_str().trim();
    let bare = title.replace('`', "");
    let repeated = shown
        .iter()
        .any(|words| !words.is_empty() && (bare.contains(words) || words.contains(&bare)));
    (!bare.is_empty() && !bare.eq_ignore_ascii_case("tool") && !repeated).then(|| title.to_owned())
}

fn drawn_call(call: &ProjectedToolCall) -> Call {
    match &call.action {
        Action::Shell { command, folder } => {
            let mut input = vec![field("command", command.text.as_str())];
            input.extend(
                folder
                    .as_ref()
                    .map(|folder| field("workdir", folder.text.as_str())),
            );
            let mut drawn = Call::new("shell", input);
            drawn.shown.push(command.text.as_str().to_owned());
            drawn.notes.extend(cut_note("The command", command));
            drawn.notes.extend(
                folder
                    .as_ref()
                    .and_then(|folder| cut_note("The folder", folder)),
            );
            drawn
        }
        Action::FileChange {
            changes,
            omitted_changes,
        } => {
            let finished = matches!(call.state, State::Completed { .. });
            let PatchChange {
                files,
                patch_text,
                paths,
                notes,
            } = patch_change(changes, *omitted_changes, finished);
            let mut drawn = Call::new("patch", vec![field("patchText", patch_text)]);
            // OpenCode draws listed files as patched, and then no error.
            if finished {
                drawn.metadata.push(field("files", files));
            }
            drawn.shown = paths;
            drawn.notes = notes;
            drawn
        }
        Action::FileRead {
            path,
            first_line,
            line_count,
        } => {
            let mut input = vec![field("path", path.as_str())];
            input.extend(first_line.map(|line| field("offset", line)));
            input.extend(line_count.map(|count| field("limit", count)));
            let mut drawn = Call::new("read", input);
            drawn.shown.push(path.as_str().to_owned());
            drawn
        }
        Action::Search { query, over } => {
            let (name, key) = match over {
                SearchOver::FileContents => ("grep", "pattern"),
                SearchOver::FileNames => ("glob", "pattern"),
                SearchOver::Web => ("websearch", "query"),
            };
            let mut input = vec![field(key, query.as_str())];
            if *over == SearchOver::FileContents {
                input.extend(
                    call.locations
                        .first()
                        .map(|place| field("path", place.path.text.as_str())),
                );
            }
            let mut drawn = Call::new(name, input);
            if *over == SearchOver::FileContents {
                drawn.notes.extend(
                    call.locations
                        .first()
                        .and_then(|place| cut_note("The path", &place.path)),
                );
            }
            drawn.shown.push(query.as_str().to_owned());
            drawn
        }
        Action::Fetch { url } => {
            let mut drawn = Call::new("webfetch", vec![field("url", url.as_str())]);
            drawn.shown.push(url.as_str().to_owned());
            drawn
        }
        Action::SubAgent {
            description,
            child_session_id,
        } => {
            // Without a description OpenCode keeps saying that the sub-agent is starting.
            let description = description
                .as_ref()
                .map(|text| text.as_str().trim())
                .filter(|text| !text.is_empty())
                .unwrap_or("no description reported");
            let mut drawn = Call::new("subagent", vec![field("description", description)]);
            drawn.metadata.extend(
                child_session_id
                    .as_deref()
                    .map(|child| field("sessionID", child)),
            );
            drawn.shown.push(description.to_owned());
            drawn
        }
        Action::NotReported => named_call(call, vec![]),
        Action::Other { input } => match input {
            ProjectedToolInput::NotReported => named_call(call, vec![]),
            ProjectedToolInput::TooLarge { bytes } => {
                let mut drawn = named_call(call, vec![]);
                drawn
                    .notes
                    .push(format!("The input was too large to keep ({bytes} bytes)"));
                drawn
            }
            ProjectedToolInput::Value(value) => named_call(call, input_fields(value)),
        },
    }
}

/// A call OpenCode has no tool for, under the agent's own name. A name that OpenCode gives a view
/// or a meaning of its own is an input instead.
fn named_call(call: &ProjectedToolCall, mut input: Fields) -> Call {
    let name = call
        .source_name
        .as_ref()
        .map(|name| name.text.as_str().split_whitespace().collect::<Vec<_>>())
        .map(|words| words.join(" "))
        .unwrap_or_default();
    let active = matches!(call.state, State::Pending | State::Running { .. });
    let title = call
        .title
        .as_ref()
        .map_or("", |title| title.text.as_str().trim());
    let mut drawn = if active
        || (!title.is_empty()
            && !title.eq_ignore_ascii_case("tool")
            && (name.is_empty()
                || name.eq_ignore_ascii_case("tool")
                || ToolKind::of_ignore_ascii_case(&name) != ToolKind::Other))
    {
        // Streaming parts expose only their name. Keep the call generic even
        // when the source uses the name of an OpenCode built-in.
        let mut label = if name.eq_ignore_ascii_case("tool") {
            String::new()
        } else {
            name.clone()
        };
        if !title.is_empty() && title != label && !title.eq_ignore_ascii_case("tool") {
            if title.starts_with(&format!("{label} ")) {
                label.clear();
            }
            if !label.is_empty() {
                label.push_str(" · ");
            }
            label.push_str(&title.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        if label.is_empty() {
            label.push_str(UNNAMED_TOOL);
        } else if ToolKind::of_ignore_ascii_case(&label) != ToolKind::Other {
            label.insert_str(0, "Using ");
        }
        let mut drawn = Call::new(&label, input);
        drawn.shown.push(title.replace('`', ""));
        drawn.notes.extend(
            call.title
                .as_ref()
                .and_then(|title| cut_note("The title", title)),
        );
        drawn
    } else if name.is_empty() || name.eq_ignore_ascii_case("tool") {
        Call::new(UNNAMED_TOOL, input)
    } else if ToolKind::of_ignore_ascii_case(&name) == ToolKind::Other {
        Call::new(&name, input)
    } else {
        input.insert(0, field("name", name.as_str()));
        Call::new(UNNAMED_TOOL, input)
    };
    drawn.shown.push(name);
    drawn.notes.extend(
        call.source_name
            .as_ref()
            .and_then(|name| cut_note("The tool's name", name)),
    );
    drawn
}

fn input_fields(value: &ProjectedInputValue) -> Fields {
    match value {
        ProjectedInputValue::Fields(fields) => fields
            .iter()
            .map(|(key, value)| (key.as_str().to_owned(), json_value(value)))
            .collect(),
        ProjectedInputValue::Null
        | ProjectedInputValue::Bool(_)
        | ProjectedInputValue::Number(_)
        | ProjectedInputValue::Text(_)
        | ProjectedInputValue::List(_) => vec![("input".to_owned(), json_value(value))],
    }
}

fn json_value(value: &ProjectedInputValue) -> Value {
    match value {
        ProjectedInputValue::Null => Value::Null,
        ProjectedInputValue::Bool(value) => Value::Bool(*value),
        ProjectedInputValue::Number(digits) => exact_number(digits),
        ProjectedInputValue::Text(text) => Value::from(text.as_str()),
        ProjectedInputValue::List(items) => items.iter().map(json_value).collect(),
        ProjectedInputValue::Fields(fields) => Value::Object(Map::from_iter(unique_names(
            fields
                .iter()
                .map(|(key, value)| (key.as_str().to_owned(), json_value(value))),
        ))),
    }
}

/// A number when an integer holds exactly these digits, else the digits as text: OpenCode would
/// write any other number through a float.
fn exact_number(digits: &str) -> Value {
    let integer = digits
        .parse::<i64>()
        .map(Number::from)
        .or_else(|_| digits.parse::<u64>().map(Number::from));
    match integer {
        Ok(number) if number.to_string() == digits => Value::Number(number),
        _ => Value::from(digits),
    }
}

/// Names that read alike once sanitised must not hide each other.
fn unique_names(fields: impl IntoIterator<Item = (String, Value)>) -> Fields {
    let mut unique: Fields = Vec::new();
    for (key, value) in fields {
        let taken = |name: &str| unique.iter().any(|(held, _)| held == name);
        let name = if taken(&key) {
            (2..)
                .map(|copy| format!("{key} ({copy})"))
                .find(|name| !taken(name))
                .unwrap_or(key)
        } else {
            key
        };
        unique.push((name, value));
    }
    unique
}

/// Only unwrap a single complete block. An earlier matching delimiter
/// means two blocks or trailing prose, which must stay literal.
fn fenced_body(text: &str) -> Option<&str> {
    let block = text.trim_matches(['\r', '\n']);
    let (opening, rest) = block.split_once('\n')?;
    let opening = opening.strip_suffix('\r').unwrap_or(opening);
    let language = opening.trim_start_matches('`');
    let marks = opening.strip_suffix(language)?;
    if marks.len() < 3
        || !language
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let prefix = rest.strip_suffix(marks)?;
    if prefix.is_empty() {
        return Some("");
    }
    let body = prefix.strip_suffix('\n')?;
    let body = body.strip_suffix('\r').unwrap_or(body);
    (!body.lines().any(|line| line == marks)).then_some(body)
}

fn displayed_output(text: &ProjectedBoundedText, finished: bool) -> Option<String> {
    let raw = text.text.as_str();
    // A running response can still grow a second block, even if its
    // current suffix looks like a closing delimiter.
    let words = if finished && !text.cut {
        fenced_body(raw).unwrap_or(raw)
    } else {
        raw
    };
    with_cut_note(text, words.trim_end())
}

fn reported(text: &ProjectedBoundedText) -> Option<String> {
    with_cut_note(text, text.text.as_str().trim_end())
}

fn with_cut_note(text: &ProjectedBoundedText, words: &str) -> Option<String> {
    let note = text
        .full_bytes
        .filter(|_| text.cut)
        .map(|bytes| format!("[output cut; {bytes} bytes in full]"));
    match (words.trim().is_empty(), note) {
        (true, note) => note,
        (false, None) => Some(words.to_owned()),
        (false, Some(note)) => Some(format!("{words}\n{note}")),
    }
}

fn text_content(text: impl Into<String>) -> ToolContent {
    ToolContent::Text(ToolTextContent {
        text: text.into(),
        ..Default::default()
    })
}

fn part_state(state: &State, input: Fields, mut metadata: Fields) -> PartState {
    let input = unique_names(input);
    if let State::Completed { exit_code, .. } | State::Failed { exit_code, .. } = state {
        metadata.extend(exit_code.map(|code| field("exit", code)));
    }
    let output_content = |output: &Option<ProjectedBoundedText>| -> Vec<ToolContent> {
        output
            .as_ref()
            .and_then(|text| displayed_output(text, true))
            .map(text_content)
            .into_iter()
            .collect()
    };
    let exit_line = |code: i32| format!("Exit code {code}");
    let refused = |kind: &str, message: String, content: Vec<ToolContent>, metadata: Fields| {
        PartState::Error(SessionMessageToolStateError {
            input: input.iter().cloned().collect(),
            error: SessionStructuredError {
                r#type: kind.to_owned(),
                message,
                ..Default::default()
            },
            content: (!content.is_empty()).then_some(content),
            metadata: (!metadata.is_empty()).then(|| metadata.into_iter().collect()),
            ..Default::default()
        })
    };
    match state {
        State::Pending => PartState::Streaming(SessionMessageToolStateStreaming {
            input: Value::Object(input.into_iter().collect()).to_string(),
            ..Default::default()
        }),
        State::Running { .. } => PartState::Running(SessionMessageToolStateRunning {
            input: input.into_iter().collect(),
            metadata: metadata.into_iter().collect(),
            ..Default::default()
        }),
        State::Completed { output, exit_code } => {
            let mut content = output_content(output);
            // OpenCode refuses a finished call without content.
            if content.is_empty() {
                content.push(text_content(NO_OUTPUT));
            }
            content.extend(exit_code.map(|code| text_content(exit_line(code))));
            PartState::Completed(SessionMessageToolStateCompleted {
                input: input.into_iter().collect(),
                content,
                metadata: (!metadata.is_empty()).then(|| metadata.into_iter().collect()),
                ..Default::default()
            })
        }
        State::Failed {
            output,
            exit_code,
            message,
        } => {
            let mut content = output_content(output);
            let exit = exit_code.map(exit_line);
            let message = match message.as_ref().and_then(reported) {
                Some(message) => {
                    content.extend(exit.map(text_content));
                    message
                }
                None if !content.is_empty() && exit.is_none() => "Failed".into(),
                None => exit.unwrap_or_else(|| "Failed; no reason reported".to_owned()),
            };
            refused("tool.execution", message, content, metadata)
        }
        State::Declined { message } => {
            let message = match message.as_ref().and_then(reported) {
                Some(message) => format!("Declined: {message}"),
                None => "Declined; no reason reported".to_owned(),
            };
            refused("permission.rejected", message, vec![], metadata)
        }
    }
}

fn tool_part(id: &str, name: String, state: PartState, time: CallTime) -> Part {
    let finished = matches!(state, PartState::Completed(_) | PartState::Error(_));
    Part::Tool(SessionMessageAssistantTool {
        r#type: Default::default(),
        id: id.to_owned(),
        name,
        executed: None,
        native: None,
        state,
        time: SessionMessageAssistantToolTime {
            created: time.created,
            ran: None,
            completed: finished.then_some(time.completed),
        },
    })
}

/// A plan as OpenCode's finished todo list.
pub(crate) fn plan_part(item_id: &str, entries: &[ProjectedPlanEntry], time: CallTime) -> Part {
    let todos: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let status = match entry.state {
                PlanEntryState::Pending => "pending",
                PlanEntryState::InProgress => "in_progress",
                PlanEntryState::Completed => "completed",
            };
            json!({"content": entry.text.as_str(), "status": status})
        })
        .collect();
    let state = State::Completed {
        output: None,
        exit_code: None,
    };
    let state = part_state(&state, vec![field("todos", todos)], vec![]);
    tool_part(item_id, "todowrite".to_owned(), state, time)
}

#[cfg(test)]
#[path = "tool_parts_test.rs"]
mod tests;
