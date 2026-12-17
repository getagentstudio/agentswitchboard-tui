//! The source-file policy over this repository, and over throwaway Git
//! repositories that show what the inventory includes.
use std::path::Path;
use std::process::Command;

use workspace_architecture_check::{
    MAXIMUM_PHYSICAL_LINES, SourceFileViolation, check_workspace_sources,
};

use crate::cargo_metadata_model::workspace_root;

#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "Assert the contract; propagate fixture errors."
)]
fn repository_sources_meet_the_size_and_naming_policy() -> Result<(), Box<dyn std::error::Error>> {
    let report = check_workspace_sources(&workspace_root().canonicalize()?)?;
    for violation in &report.violations {
        eprintln!("source file policy: {violation}");
    }
    assert!(
        report.checked_files > 0,
        "the inventory found no Rust or TypeScript sources"
    );
    assert_eq!(report.violations, Vec::new());
    eprintln!(
        "source file policy PASS: {} files (maximum {MAXIMUM_PHYSICAL_LINES} physical lines)",
        report.checked_files
    );
    Ok(())
}

fn git(root: &Path, arguments: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let status = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(arguments)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {arguments:?} exited {status}").into())
    }
}

fn write(root: &Path, path: &str, contents: &str) -> Result<(), Box<dyn std::error::Error>> {
    let full_path = root.join(path);
    if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(full_path, contents)?;
    Ok(())
}

#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "Assert the contract; propagate fixture errors."
)]
fn tracked_and_new_sources_are_checked_and_ignored_ones_are_not()
-> Result<(), Box<dyn std::error::Error>> {
    let repository = tempfile::tempdir()?;
    let root = repository.path();
    git(root, &["init", "--quiet"])?;
    let oversized = "x\n".repeat(MAXIMUM_PHYSICAL_LINES + 1);
    write(root, ".gitignore", "/target/\n/tmp/\n")?;
    write(root, "crates/a/src/tracked_reader.rs", &oversized)?;
    git(root, &["add", "--", "crates/a/src/tracked_reader.rs"])?;
    write(root, "apps/x/src/codec.ts", "export {};\n")?;
    write(root, "apps/x/src/view.tsx", "export {};\n")?;
    write(root, "target/debug/build_output.rs", &oversized)?;
    write(root, "tmp/scratch.rs", &oversized)?;
    write(root, "docs/notes.md", &oversized)?;

    let report = check_workspace_sources(root)?;

    assert_eq!(report.checked_files, 3);
    assert_eq!(
        report.violations,
        vec![
            SourceFileViolation::SingleWordName {
                path: "apps/x/src/codec.ts".to_owned()
            },
            SourceFileViolation::SingleWordName {
                path: "apps/x/src/view.tsx".to_owned()
            },
            SourceFileViolation::TooManyLines {
                path: "crates/a/src/tracked_reader.rs".to_owned(),
                physical_lines: MAXIMUM_PHYSICAL_LINES + 1,
            },
        ]
    );
    Ok(())
}

#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "Assert the contract; propagate fixture errors."
)]
fn a_tracked_source_that_cannot_be_read_fails_closed() -> Result<(), Box<dyn std::error::Error>> {
    let repository = tempfile::tempdir()?;
    let root = repository.path();
    git(root, &["init", "--quiet"])?;
    write(root, "crates/a/src/session_reader.rs", "fn read() {}\n")?;
    git(root, &["add", "--", "crates/a/src/session_reader.rs"])?;
    std::fs::remove_file(root.join("crates/a/src/session_reader.rs"))?;

    let error = check_workspace_sources(root)
        .err()
        .ok_or("a missing tracked source must not pass")?;

    assert!(error.to_string().contains("read source"), "{error}");
    Ok(())
}

#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "Assert the contract; propagate fixture errors."
)]
fn a_directory_outside_git_cannot_report_an_empty_pass() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let outside = directory.path().join("not-a-repository");
    std::fs::create_dir(&outside)?;
    assert!(check_workspace_sources(&outside).is_err());
    Ok(())
}
