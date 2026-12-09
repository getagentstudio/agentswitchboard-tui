//! Source-file policy for every Rust and TypeScript source the repository holds
//! (tracked, or new and not ignored): a hand-written file stays at or under
//! [`MAXIMUM_PHYSICAL_LINES`], and every module file is named for its
//! responsibility in at least two words.
//!
//! The upper bound of the owner's "2–3 word" naming standard is a review
//! judgment in `REVIEW.md`; only the single-word floor is mechanical.
use std::fmt;
use std::path::Path;
use std::process::Command;

use crate::ArchitectureError;

/// Physical-line cap for hand-written Rust and TypeScript files.
pub const MAXIMUM_PHYSICAL_LINES: usize = 600;

const SOURCE_EXTENSIONS: &[&str] = &["rs", "ts", "tsx"];

/// Conventional entry points whose single-word names the toolchains choose.
const ENTRY_POINT_FILE_NAMES: &[&str] = &[
    "lib.rs", "main.rs", "mod.rs", "error.rs", "build.rs", "main.ts", "index.ts",
];

/// Single-word files that predate the policy, pinned by repository path. A new
/// file never joins this list; it only shrinks as these are renamed.
const GRANDFATHERED_SINGLE_WORD_PATHS: &[&str] = &[
    // Bun build entry, invoked by path from `verify-stage1-local-gateway.ts`.
    "apps/agentswitchboard-tui/build.ts",
    // OpenCode TUI plugin entry; build, materializer and verification drivers name it.
    "apps/agentswitchboard-tui/src/plugins/switchboard-stage1/tui.tsx",
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceFileViolation {
    TooManyLines { path: String, physical_lines: usize },
    SingleWordName { path: String },
}

impl fmt::Display for SourceFileViolation {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyLines {
                path,
                physical_lines,
            } => write!(
                output,
                "{path:?} has {physical_lines} physical lines (maximum {MAXIMUM_PHYSICAL_LINES}); split it by responsibility"
            ),
            Self::SingleWordName { path } => write!(
                output,
                "{path:?} is a single-word module file; name it for its responsibility in 2-3 words"
            ),
        }
    }
}

/// The policy's reading of one repository: how many sources it checked and
/// what broke the policy.
#[derive(Debug)]
pub struct SourceFileReport {
    pub checked_files: usize,
    pub violations: Vec<SourceFileViolation>,
}

/// Count newline-terminated lines plus a final unterminated line, so a file's
/// count matches what an editor shows.
#[must_use]
pub fn count_physical_lines(contents: &[u8]) -> usize {
    let newlines = contents.iter().filter(|&&byte| byte == b'\n').count();
    let unterminated_tail = contents.last().is_some_and(|&byte| byte != b'\n');
    newlines + usize::from(unterminated_tail)
}

/// Apply the policy to one source file at `path` (repository-relative, `/`
/// separated). Files that are not Rust or TypeScript sources pass.
#[must_use]
pub fn check_source_file(path: &str, contents: &[u8]) -> Vec<SourceFileViolation> {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, extension)) = split_file_name(file_name) else {
        return Vec::new();
    };
    if !SOURCE_EXTENSIONS.contains(&extension) {
        return Vec::new();
    }
    let mut violations = Vec::new();
    let physical_lines = count_physical_lines(contents);
    if physical_lines > MAXIMUM_PHYSICAL_LINES && !is_generated(contents) {
        violations.push(SourceFileViolation::TooManyLines {
            path: path.to_owned(),
            physical_lines,
        });
    }
    if responsibility_word_count(stem) < 2
        && !is_entry_point(stem, extension)
        && !GRANDFATHERED_SINGLE_WORD_PATHS.contains(&path)
    {
        violations.push(SourceFileViolation::SingleWordName {
            path: path.to_owned(),
        });
    }
    violations
}

/// Check every Rust and TypeScript source Git lists under `root`: tracked
/// files and new files that are not ignored. Submodule contents are not listed.
pub fn check_workspace_sources(root: &Path) -> Result<SourceFileReport, ArchitectureError> {
    let paths = list_source_paths(root)?;
    let mut violations = Vec::new();
    for path in &paths {
        let full_path = root.join(path);
        let contents = std::fs::read(&full_path).map_err(|source| ArchitectureError::File {
            operation: "read source",
            path: full_path,
            source,
        })?;
        violations.extend(check_source_file(path, &contents));
    }
    Ok(SourceFileReport {
        checked_files: paths.len(),
        violations,
    })
}

fn list_source_paths(root: &Path) -> Result<Vec<String>, ArchitectureError> {
    let arguments = [
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        "*.rs",
        "*.ts",
        "*.tsx",
    ];
    let command = format!("git {}", arguments.join(" "));
    let output = Command::new("git")
        .current_dir(root)
        .args(arguments)
        .output()
        .map_err(|source| ArchitectureError::CommandIo {
            command: command.clone(),
            source,
        })?;
    if !output.status.success() {
        return Err(ArchitectureError::CommandFailed {
            command,
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    let listing = String::from_utf8(output.stdout)
        .map_err(|source| ArchitectureError::OutputEncoding { command, source })?;
    let mut paths: Vec<String> = listing
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Split `name.test.ts` into (`name`, `ts`): the stem ends at the first dot so
/// role suffixes such as `.test` do not count as words.
fn split_file_name(file_name: &str) -> Option<(&str, &str)> {
    let (stem, _) = file_name.split_once('.')?;
    let (_, extension) = file_name.rsplit_once('.')?;
    Some((stem, extension))
}

fn responsibility_word_count(stem: &str) -> usize {
    let stem = stem.strip_suffix("_test").unwrap_or(stem);
    stem.split(['_', '-'])
        .filter(|word| !word.is_empty())
        .count()
}

fn is_entry_point(stem: &str, extension: &str) -> bool {
    let stem = stem.strip_suffix("_test").unwrap_or(stem);
    ENTRY_POINT_FILE_NAMES.contains(&format!("{stem}.{extension}").as_str())
}

/// Generated files carry a first-line marker such as `// Generated by ...` or
/// `// @generated`; they are regenerated, not split by hand.
fn is_generated(contents: &[u8]) -> bool {
    let first_line = contents
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    first_line.starts_with(b"// Generated ") || first_line.starts_with(b"// @generated")
}

#[cfg(test)]
#[path = "source_file_policy_test.rs"]
mod tests;
