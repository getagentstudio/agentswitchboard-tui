//! The folder every answer names, because the gateway's session list reports none.

/// OpenCode draws a path inside a session's folder relative to it. No real path is inside this
/// one, so every path is drawn whole.
pub const UNREPORTED_FOLDER: &str = "/session folder not reported";

/// Where OpenCode starts the reader's own editor. It takes this folder only when it isn't
/// written `/`.
pub(crate) const PROJECT_FOLDER: &str = "/.";

#[cfg(test)]
#[path = "session_folder_test.rs"]
mod tests;
