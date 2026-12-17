//! Every workspace crate inherits the workspace lint set (`[lints] workspace =
//! true`) and declares its test targets explicitly (`autotests = false`).
use crate::cargo_metadata_model::{read_metadata, workspace_root};

#[derive(Debug, Eq, PartialEq)]
enum ManifestGap {
    WorkspaceLintsNotInherited,
    AutomaticTestDiscovery,
}

/// Read the two settings from manifest text, section by section. Comments and
/// whitespace around `=` are tolerated; inline tables are not part of the form.
fn manifest_gaps(manifest: &str) -> Vec<ManifestGap> {
    let mut section = "";
    let mut inherits_lints = false;
    let mut autotests_off = false;
    for raw_line in manifest.lines() {
        let line = raw_line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') {
            section = line;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (section, key.trim(), value.trim()) {
            ("[lints]", "workspace", "true") => inherits_lints = true,
            ("[package]", "autotests", "false") => autotests_off = true,
            _ => {}
        }
    }
    let mut gaps = Vec::new();
    if !inherits_lints {
        gaps.push(ManifestGap::WorkspaceLintsNotInherited);
    }
    if !autotests_off {
        gaps.push(ManifestGap::AutomaticTestDiscovery);
    }
    gaps
}

#[test]
fn every_workspace_crate_inherits_lints_and_declares_tests()
-> Result<(), Box<dyn std::error::Error>> {
    let metadata = read_metadata(&workspace_root())?;
    let mut failures = Vec::new();
    for package in metadata.members() {
        let manifest = std::fs::read_to_string(&package.manifest_path)?;
        let gaps = manifest_gaps(&manifest);
        if !gaps.is_empty() {
            failures.push(format!("{}: {gaps:?}", package.name));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n").into())
    }
}

#[test]
fn a_conforming_manifest_has_no_gaps() {
    let manifest = "[package]\nname = \"a\"\nautotests = false # explicit [[test]] targets\n\n[lints]\nworkspace = true\n";
    assert_eq!(manifest_gaps(manifest), Vec::new());
}

#[test]
fn missing_or_misplaced_settings_are_gaps() {
    for (manifest, expected) in [
        (
            "[package]\nname = \"a\"\n",
            vec![
                ManifestGap::WorkspaceLintsNotInherited,
                ManifestGap::AutomaticTestDiscovery,
            ],
        ),
        (
            "[package]\nautotests = true\n[lints]\nworkspace = true\n",
            vec![ManifestGap::AutomaticTestDiscovery],
        ),
        (
            "[package]\nautotests = false\n[lints]\nworkspace = false\n",
            vec![ManifestGap::WorkspaceLintsNotInherited],
        ),
        (
            "[package]\nautotests = false\n[dependencies]\nworkspace = true\n",
            vec![ManifestGap::WorkspaceLintsNotInherited],
        ),
        (
            "[package]\n# autotests = false\n[lints]\nworkspace = true\n",
            vec![ManifestGap::AutomaticTestDiscovery],
        ),
    ] {
        assert_eq!(manifest_gaps(manifest), expected, "{manifest}");
    }
}
