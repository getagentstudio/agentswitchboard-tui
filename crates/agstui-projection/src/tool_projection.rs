use crate::{
    ProjectedBoundedText, ProjectedChangeKind, ProjectedFileChange, ProjectedFileDiff,
    ProjectedFileLocation, ProjectedToolAction, ProjectedToolCall, ProjectedToolInput,
    ProjectedToolState, SanitizedText, tool_input::recorded_input,
};
use switchboard_session_payloads::{
    BoundedText, FileChange, FileChangeKind, FileDiff, RawInput, ToolAction, ToolCall, ToolState,
};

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
    /// `item` is the wire text `call` was read from.
    pub(crate) fn project(item_id: String, call: ToolCall, item: &str) -> serde_json::Result<Self> {
        Ok(Self {
            item_id,
            source_name: call.source_name.map(Into::into),
            kind: call.kind,
            title: call.title.map(Into::into),
            action: project_action(call.action, item)?,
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
        })
    }
}

impl From<FileChange> for ProjectedFileChange {
    fn from(change: FileChange) -> Self {
        Self {
            path: change.path.into(),
            kind: match change.change {
                FileChangeKind::Added => ProjectedChangeKind::Added,
                FileChangeKind::Changed => ProjectedChangeKind::Changed,
                FileChangeKind::Removed => ProjectedChangeKind::Removed,
                FileChangeKind::Moved { from } => ProjectedChangeKind::Moved {
                    from: SanitizedText::sanitize(&from),
                },
            },
            diff: match change.diff {
                None => ProjectedFileDiff::NotReported,
                Some(FileDiff::Texts { old, new }) => ProjectedFileDiff::Texts {
                    old: old.as_deref().map(SanitizedText::sanitize),
                    new: SanitizedText::sanitize(&new),
                },
                Some(FileDiff::UnifiedPatch { patch }) => ProjectedFileDiff::UnifiedPatch {
                    patch: SanitizedText::sanitize(&patch),
                },
                Some(FileDiff::Cut { bytes }) => ProjectedFileDiff::Cut { bytes: bytes.get() },
            },
        }
    }
}

fn project_action(action: ToolAction, item: &str) -> serde_json::Result<ProjectedToolAction> {
    Ok(match action {
        ToolAction::NotReported => ProjectedToolAction::NotReported,
        ToolAction::Shell { command, folder } => ProjectedToolAction::Shell {
            command: command.into(),
            folder: folder.map(Into::into),
        },
        ToolAction::FileChange {
            changes,
            omitted_changes,
        } => ProjectedToolAction::FileChange {
            changes: changes.into_iter().map(Into::into).collect(),
            omitted_changes: omitted_changes.map(|n| n.get()),
        },
        ToolAction::FileRead { path, lines } => ProjectedToolAction::FileRead {
            path: SanitizedText::sanitize(&path),
            first_line: lines.map(|r| r.first_line()),
            line_count: lines.map(|r| r.line_count()),
        },
        ToolAction::Search { query, over } => ProjectedToolAction::Search {
            query: SanitizedText::sanitize(&query),
            over,
        },
        ToolAction::Fetch { url } => ProjectedToolAction::Fetch {
            url: SanitizedText::sanitize(&url),
        },
        ToolAction::SubAgent { description, child } => ProjectedToolAction::SubAgent {
            description: description.as_deref().map(SanitizedText::sanitize),
            child_session_id: child.map(|c| c.session_id.as_str().to_owned()),
        },
        ToolAction::Other { input } => ProjectedToolAction::Other {
            input: match input {
                RawInput::NotReported => ProjectedToolInput::NotReported,
                RawInput::TooLarge { bytes } => ProjectedToolInput::TooLarge { bytes: bytes.get() },
                // The parsed value may already have rounded a number.
                RawInput::Value { .. } => ProjectedToolInput::Value(recorded_input(item)?),
            },
        },
    })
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
