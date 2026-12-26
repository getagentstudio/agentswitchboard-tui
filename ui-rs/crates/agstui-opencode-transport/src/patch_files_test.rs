use super::{code_span, patch_change};
use agstui_projection::{
    ProjectedBoundedText, ProjectedChangeKind, ProjectedFileChange, ProjectedFileDiff,
    SanitizedText,
};

fn notes(kind: ProjectedChangeKind, patch: &str) -> Vec<String> {
    let change = ProjectedFileChange {
        path: ProjectedBoundedText {
            text: SanitizedText::sanitize("a.rs"),
            cut: false,
            full_bytes: None,
        },
        kind,
        diff: ProjectedFileDiff::UnifiedPatch {
            patch: SanitizedText::sanitize(patch),
        },
    };
    patch_change(&[change], None, true).notes
}

/// Catches a patch without a hunk taken for a drawn one, because a line mentions the mark.
#[test]
fn only_a_line_that_starts_a_hunk_makes_a_patch_drawable() {
    let missing = "`a.rs`: the reported diff has no lines to draw";
    for patch in ["", "Binary files differ @@ here"] {
        assert_eq!(notes(ProjectedChangeKind::Changed, patch), [missing]);
    }
    assert!(notes(ProjectedChangeKind::Changed, "@@ -1 +1 @@\n-a\n+b\n").is_empty());
}

/// Catches an empty code span, which Markdown reads as an open one.
#[test]
fn a_move_without_its_source_says_so_in_words() {
    let from = SanitizedText::sanitize("");
    assert_eq!(
        notes(ProjectedChangeKind::Moved { from }, "@@ -1 +1 @@\n-a\n+b\n"),
        ["`a.rs`: moved, from where was not reported"]
    );
}

/// Catches text that Markdown would change: a fence inside it, or a space at both ends.
#[test]
fn a_code_span_keeps_its_text_as_written() {
    for (text, span) in [
        ("a.rs", "`a.rs`"),
        (" a.rs", "` a.rs`"),
        (" a.rs ", "`  a.rs  `"),
        ("a`b", "`` a`b ``"),
    ] {
        assert_eq!(code_span(text), span);
    }
}
