//! OpenCode project identity for a session on its selected Mac.
pub(crate) const UNKNOWN_PROJECT: &str = "unknown-folder";

pub(crate) fn project_id(machine: &str, folder: &str) -> String {
    if machine.is_empty() || !folder.starts_with('/') || folder == UNREPORTED_FOLDER {
        return UNKNOWN_PROJECT.into();
    }
    // JSON encodes both components reversibly even when a name contains separators.
    serde_json::json!([machine, folder]).to_string()
}

/// OpenCode draws a path inside a session's folder relative to it. No real path is inside this
/// one, so every path is drawn whole.
pub const UNREPORTED_FOLDER: &str = "/session folder not reported";

/// Where OpenCode starts the reader's own editor. It takes this folder only when it isn't
/// written `/`.
pub(crate) const PROJECT_FOLDER: &str = "/.";

#[cfg(test)]
#[path = "session_folder_test.rs"]
mod tests;
