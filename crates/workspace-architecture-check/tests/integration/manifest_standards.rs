//! All members use Apache-2.0. Only the audited peer FFI boundary can opt out of lint inheritance.
use crate::cargo_metadata_model::{read_metadata, workspace_root};

pub(crate) fn valid_member_license(license: Option<&str>, license_file: Option<&str>) -> bool {
    license == Some("Apache-2.0") && license_file.is_none()
}

#[test]
fn only_the_apache_identifier_without_a_license_file_is_valid() {
    assert!(valid_member_license(Some("Apache-2.0"), None));
    for (license, file) in [
        (None, None),
        (Some("MIT OR Apache-2.0"), None),
        (Some("FSL-1.1-ALv2"), None),
        (None, Some("LICENSE")),
        (Some("Apache-2.0"), Some("LICENSE")),
    ] {
        assert!(!valid_member_license(license, file), "{license:?} {file:?}");
    }
}

#[derive(Debug, Eq, PartialEq)]
enum ManifestGap {
    WorkspaceLintsNotInherited,
    AutomaticTestDiscovery,
    PeerLintMismatch,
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
        if !valid_member_license(package.license.as_deref(), package.license_file.as_deref()) {
            failures.push(format!("{}: expected Apache-2.0 only", package.name));
        }
        let manifest = std::fs::read_to_string(&package.manifest_path)?;
        let gaps = package_gaps(&package.name, &manifest)?;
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

fn package_gaps(
    name: &str,
    manifest: &str,
) -> Result<Vec<ManifestGap>, Box<dyn std::error::Error>> {
    let mut gaps = manifest_gaps(manifest);
    if name == "local-peer-auth" {
        let actual: toml::Table = toml::from_str(manifest)?;
        let workspace: toml::Table = toml::from_str(include_str!("../../../../Cargo.toml"))?;
        let lints = actual.get("lints").ok_or("missing lints")?;
        let expected = workspace
            .get("workspace")
            .and_then(|w| w.get("lints"))
            .and_then(|l| l.get("clippy"))
            .ok_or("missing workspace clippy")?;
        let mut rust = workspace
            .get("workspace")
            .and_then(|w| w.get("lints"))
            .and_then(|l| l.get("rust"))
            .and_then(toml::Value::as_table)
            .ok_or("missing workspace rust")?
            .clone();
        let original = rust.insert("unsafe_code".into(), toml::Value::String("deny".into()));
        if original.as_ref().and_then(toml::Value::as_str) == Some("forbid")
            && lints.get("rust").and_then(toml::Value::as_table) == Some(&rust)
            && lints.get("clippy") == Some(expected)
            && expected
                .as_table()
                .is_some_and(|t| t.len() >= 34 && t.values().all(|v| v.as_str() == Some("deny")))
        {
            gaps.retain(|g| *g != ManifestGap::WorkspaceLintsNotInherited);
        } else {
            gaps.push(ManifestGap::PeerLintMismatch)
        }
    }
    Ok(gaps)
}

#[test]
fn peer_exception_cannot_weaken_lints_or_spread() {
    let manifest = include_str!("../../../local-peer-auth/Cargo.toml");
    for weak in [
        manifest.replace("[lints.rust]", "[lints.rust]\nwarnings = \"allow\""),
        manifest
            .lines()
            .filter(|line| !line.starts_with("unexpected_cfgs"))
            .collect::<Vec<_>>()
            .join("\n"),
    ] {
        assert!(
            package_gaps("local-peer-auth", &weak)
                .unwrap()
                .contains(&ManifestGap::PeerLintMismatch)
        );
    }
    assert!(
        package_gaps("local-peer-auth", manifest)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        package_gaps("other", manifest).unwrap(),
        [ManifestGap::WorkspaceLintsNotInherited]
    );
    for key in [
        "unsafe_code",
        "unwrap_used",
        "allow_attributes",
        "indexing_slicing",
    ] {
        let weak = manifest.replace(&format!("{key} = \"deny\""), &format!("{key} = \"warn\""));
        assert!(
            package_gaps("local-peer-auth", &weak)
                .unwrap()
                .contains(&ManifestGap::PeerLintMismatch)
        );
    }
    assert_eq!(
        package_gaps(
            "local-peer-auth",
            &manifest.replace("autotests = false", "autotests = true")
        )
        .unwrap(),
        [ManifestGap::AutomaticTestDiscovery]
    );
}
