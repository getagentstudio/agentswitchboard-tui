use crate::{
    ProjectedBoundedText, ProjectedFileLocation, ProjectedToolAction, ProjectedToolCall,
    ProjectedToolState, SanitizedText,
};
use switchboard_session_payloads::{BoundedText, RawInput, ToolAction, ToolCall, ToolState};

impl From<BoundedText> for ProjectedBoundedText {
    fn from(value: BoundedText) -> Self {
        Self {
            text: SanitizedText::sanitize(value.text()),
            cut: value.is_cut(),
            full_bytes: value.full_bytes().map(|n| n.get()),
        }
    }
}

impl ProjectedToolCall {
    pub(crate) fn project(item_id: String, call: ToolCall) -> Self {
        Self {
            item_id,
            source_name: call.source_name.map(Into::into),
            kind: call.kind,
            title: call.title.map(Into::into),
            action: call.action.into(),
            state: call.state.into(),
            locations: call
                .locations
                .into_iter()
                .map(|location| ProjectedFileLocation {
                    path: location.path.into(),
                    line: location.line,
                })
                .collect(),
            omitted_locations: call.omitted_locations.map(|n| n.get()),
        }
    }
}

impl From<ToolAction> for ProjectedToolAction {
    fn from(action: ToolAction) -> Self {
        match action {
            ToolAction::NotReported => Self::NotReported,
            ToolAction::Shell { command, folder } => Self::Shell {
                command: command.into(),
                folder: folder.map(Into::into),
            },
            ToolAction::FileChange {
                changes,
                omitted_changes,
            } => Self::FileChange {
                changed_paths: changes.into_iter().map(|c| c.path.into()).collect(),
                omitted_changes: omitted_changes.map(|n| n.get()),
            },
            ToolAction::FileRead { path, lines } => Self::FileRead {
                path: SanitizedText::sanitize(&path),
                first_line: lines.map(|r| r.first_line()),
                line_count: lines.map(|r| r.line_count()),
            },
            ToolAction::Search { query, over } => Self::Search {
                query: SanitizedText::sanitize(&query),
                over,
            },
            ToolAction::Fetch { url } => Self::Fetch {
                url: SanitizedText::sanitize(&url),
            },
            ToolAction::SubAgent { description, child } => Self::SubAgent {
                description: description.as_deref().map(SanitizedText::sanitize),
                child_session_id: child.map(|c| c.session_id.as_str().to_owned()),
            },
            ToolAction::Other { input } => {
                let (summary, truncated_bytes) = match input {
                    RawInput::NotReported => ("Input not reported".into(), None),
                    RawInput::TooLarge { bytes } => ("Input too large".into(), Some(bytes.get())),
                    RawInput::Value { value } => (value.to_string(), None),
                };
                Self::Other {
                    summary: SanitizedText::sanitize(&summary),
                    truncated_bytes,
                }
            }
        }
    }
}

impl From<ToolState> for ProjectedToolState {
    fn from(state: ToolState) -> Self {
        match state {
            ToolState::Pending => Self::Pending,
            ToolState::Running { output_so_far } => Self::Running {
                output_so_far: output_so_far.map(Into::into),
            },
            ToolState::Completed { output, exit_code } => Self::Completed {
                output: output.map(Into::into),
                exit_code,
            },
            ToolState::Failed {
                output,
                exit_code,
                message,
            } => Self::Failed {
                output: output.map(Into::into),
                exit_code,
                message: message.map(Into::into),
            },
            ToolState::Declined { message } => Self::Declined {
                message: message.map(Into::into),
            },
        }
    }
}
