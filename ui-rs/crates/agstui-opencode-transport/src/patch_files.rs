//! A file change as the file list OpenCode's patch view draws, and the lines for what it can't.
use crate::line_diff::{changed_lines, has_hunk, unified_diff};
use agstui_projection::{ProjectedChangeKind, ProjectedFileChange, ProjectedFileDiff};
use serde::Serialize;
use serde_json::{Value, json};

/// One entry of the patch part's `files` metadata, under the keys OpenCode reads.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PatchFile<'a> {
    r#type: &'static str,
    relative_path: &'a str,
    /// Where the file was before the change.
    file_path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_path: Option<&'a str>,
    patch: &'a str,
    additions: usize,
    deletions: usize,
}

pub(crate) struct PatchChange {
    pub files: Vec<Value>,
    /// Names the files in the form OpenCode reads while a patch has no result.
    pub patch_text: String,
    pub paths: Vec<String>,
    pub notes: Vec<String>,
}

/// `finished` changes draw their files; any other change only names them.
pub(crate) fn patch_change(
    changes: &[ProjectedFileChange],
    omitted: Option<u64>,
    finished: bool,
) -> PatchChange {
    let mut drawn = PatchChange {
        files: vec![],
        patch_text: String::new(),
        paths: changes
            .iter()
            .map(|change| shown_path(change).to_owned())
            .collect(),
        notes: vec![],
    };
    for change in changes {
        let path = shown_path(change);
        let (kind, verb, source) = match &change.kind {
            ProjectedChangeKind::Added => ("add", "Add", None),
            ProjectedChangeKind::Changed => ("update", "Update", None),
            ProjectedChangeKind::Removed => ("delete", "Delete", None),
            ProjectedChangeKind::Moved { from } => ("move", "Update", Some(from.as_str())),
        };
        drawn
            .patch_text
            .push_str(&format!("*** {verb} File: {}\n", one_line(path)));
        let mut say = |what: String| drawn.notes.push(format!("{}: {what}", code_span(path)));
        if let Some(bytes) = change.path.full_bytes.filter(|_| change.path.cut) {
            say(format!("the path was cut ({bytes} bytes in full)"));
        }
        if let Some(source) = source {
            say(if source.is_empty() {
                "moved, from where was not reported".to_owned()
            } else {
                format!("moved from {}", code_span(source))
            });
        }
        if !finished {
            continue;
        }
        let (patch, missing) = drawn_diff(change);
        if let Some(missing) = missing {
            say(missing);
        }
        let (additions, deletions) = changed_lines(&patch);
        drawn.files.push(json!(PatchFile {
            r#type: kind,
            relative_path: path,
            file_path: source.filter(|source| !source.is_empty()).unwrap_or(path),
            move_path: source.map(|_| path),
            patch: &patch,
            additions,
            deletions,
        }));
    }
    // The unfinished patch row has room for one path.
    if !finished && changes.len() > 1 {
        let paths: Vec<_> = drawn.paths.iter().map(|path| code_span(path)).collect();
        drawn
            .notes
            .insert(0, format!("Files: {}", paths.join(", ")));
    }
    if let Some(omitted) = omitted {
        drawn.notes.push(match omitted {
            1 => "1 more changed file is not listed".to_owned(),
            count => format!("{count} more changed files are not listed"),
        });
    }
    drawn
}

/// OpenCode drops a file without a path from the list.
fn shown_path(change: &ProjectedFileChange) -> &str {
    match change.path.text.as_str() {
        "" => "(path not reported)",
        path => path,
    }
}

/// The patch to draw, and what to say when it doesn't show the change.
fn drawn_diff(change: &ProjectedFileChange) -> (String, Option<String>) {
    let missing = |why: &str| (String::new(), Some(why.to_owned()));
    match &change.diff {
        ProjectedFileDiff::NotReported => missing("the diff was not reported"),
        ProjectedFileDiff::Cut { bytes } => {
            missing(&format!("the diff was cut ({bytes} bytes in full)"))
        }
        ProjectedFileDiff::Texts { old, new } => {
            let before = old.as_ref().map_or("", |old| old.as_str());
            match unified_diff(before, new.as_str()) {
                Some(patch) => (
                    patch,
                    (old.is_none() && change.kind != ProjectedChangeKind::Added)
                        .then(|| "the text before the change was not reported".to_owned()),
                ),
                None => missing("the reported texts are equal"),
            }
        }
        ProjectedFileDiff::UnifiedPatch { patch } if has_hunk(patch.as_str()) => {
            (patch.as_str().to_owned(), None)
        }
        ProjectedFileDiff::UnifiedPatch { .. } => missing("the reported diff has no lines to draw"),
    }
}

fn one_line(text: &str) -> String {
    text.split(['\n', '\t']).collect::<Vec<_>>().join(" ")
}

/// Text drawn as written inside a line that OpenCode reads as Markdown.
fn code_span(text: &str) -> String {
    let text = one_line(text);
    let longest = text
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    // Markdown takes one space off both ends when there is one at each.
    let padded = text.starts_with(' ') && text.ends_with(' ');
    if longest == 0 && !padded {
        return format!("`{text}`");
    }
    let fence = "`".repeat(longest + 1);
    format!("{fence} {text} {fence}")
}

#[cfg(test)]
#[path = "patch_files_test.rs"]
mod tests;
