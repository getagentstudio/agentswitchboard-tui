use crate::cargo_metadata_model::{CargoMetadata, DependencyKind, read_metadata, workspace_root};
use std::{collections::BTreeSet, fs, path::Path};

const LAUNCHER: &str = "agstui-launcher";
const AUTH: &str = "local-peer-auth";
const DISALLOWED: &[&str] = &[
    "env::vars",
    "env::vars_os",
    "env_remove",
    "extra-plugin",
    "gateway-socket",
    "BUN_BE_BUN",
    "BUN_OPTIONS",
    "NODE_OPTIONS",
    "DYLD_",
    "serde",
    "tokio",
    "hyper",
    "reqwest",
];
type Check = Result<(), String>;

fn check_dependencies(metadata: &CargoMetadata) -> Check {
    for member in metadata.members() {
        for edge in &member.dependencies {
            if edge.name == LAUNCHER {
                return Err(format!("{} depends on launcher", member.name));
            }
        }
    }
    for (name, allowed, direct) in [
        (
            LAUNCHER,
            &[
                LAUNCHER,
                AUTH,
                "rustix",
                "bitflags",
                "errno",
                "libc",
                "linux-raw-sys",
                "windows-sys",
                "windows-link",
            ][..],
            &[AUTH, "rustix"][..],
        ),
        (AUTH, &[AUTH, "libc"][..], &["libc"][..]),
    ] {
        let root = metadata
            .members()
            .find(|p| p.name == name)
            .ok_or_else(|| format!("missing {name}"))?;
        let deps: BTreeSet<_> = root
            .dependencies
            .iter()
            .filter(|d| d.kind != Some(DependencyKind::Dev))
            .map(|d| d.name.as_str())
            .collect();
        if deps != direct.iter().copied().collect() {
            return Err(format!("{name} direct dependencies {deps:?}"));
        }
        let mut pending = vec![&root.id];
        let mut visited = BTreeSet::new();
        let mut names = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let package = metadata
                .packages
                .iter()
                .find(|p| p.id == *id)
                .ok_or("unknown package")?;
            if package
                .targets
                .iter()
                .any(|t| t.kind.iter().any(|k| k == "proc-macro"))
            {
                return Err(format!("proc-macro {}", package.name));
            }
            if !names.insert(package.name.as_str()) || !allowed.contains(&package.name.as_str()) {
                return Err(format!("unexpected dependency {id}"));
            }
            let node = metadata
                .resolve
                .nodes
                .iter()
                .find(|n| n.id == *id)
                .ok_or("missing resolve node")?;
            for edge in &node.deps {
                if edge
                    .dep_kinds
                    .iter()
                    .any(|k| k.kind != Some(DependencyKind::Dev))
                {
                    pending.push(&edge.pkg);
                }
            }
        }
        if names.len() != allowed.len() {
            return Err(format!("{name} incomplete closure {names:?}"));
        }
    }
    Ok(())
}

fn check_manifest(text: &str, build_script: bool, launcher: bool) -> Check {
    let manifest: toml::Table = toml::from_str(text).map_err(|e| format!("{e}"))?;
    if manifest.contains_key("features") {
        return Err("features".into());
    }
    if build_script
        || manifest
            .get("package")
            .and_then(|p| p.get("build"))
            .is_some()
    {
        return Err("build script".into());
    }
    if launcher
        && manifest
            .get("lints")
            .and_then(|v| v.get("workspace"))
            .and_then(toml::Value::as_bool)
            != Some(true)
    {
        return Err("workspace lints".into());
    }
    Ok(())
}

fn collect_sources(dir: &Path, sources: &mut Vec<String>) -> std::io::Result<()> {
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        if path.is_symlink() {
            return Err(std::io::Error::other("linked source"));
        }
        if path.is_dir() {
            collect_sources(&path, sources)?
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && !path.to_string_lossy().ends_with("_test.rs")
        {
            sources.push(fs::read_to_string(path)?)
        }
    }
    Ok(())
}

fn check_sources(files: &[String], launcher: bool) -> Check {
    let (max_files, max_lines) = if launcher { (3, 350) } else { (2, 250) };
    let lines: usize = files.iter().map(|s| s.lines().count()).sum();
    if files.is_empty() || files.len() > max_files || lines > max_lines {
        return Err(format!(
            "{} files, {lines} lines exceed {max_files}/{max_lines} or empty",
            files.len()
        ));
    }
    if launcher {
        for source in files {
            let compact: String = source.chars().filter(|c| !c.is_whitespace()).collect();
            for pattern in DISALLOWED
                .iter()
                .chain(["#[allow(", "#[expect(", "#![allow(", "#![expect("].iter())
            {
                if compact.contains(pattern) {
                    return Err(format!("forbidden {pattern}"));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn production_closures_manifests_and_sources_are_bounded() -> Result<(), Box<dyn std::error::Error>>
{
    let root = workspace_root();
    let metadata = read_metadata(&root)?;
    check_dependencies(&metadata)?;
    for name in [LAUNCHER, AUTH] {
        let dir = root.join("crates").join(name);
        let text = fs::read_to_string(dir.join("Cargo.toml"))?;
        check_manifest(&text, dir.join("build.rs").try_exists()?, name == LAUNCHER)?;
        let mut sources = vec![];
        collect_sources(&dir.join("src"), &mut sources)?;
        check_sources(&sources, name == LAUNCHER).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(())
}

#[test]
fn added_packages_and_proc_macros_fail_even_on_build_edges() {
    use crate::cargo_metadata_model::{CargoDependency, CargoDependencyKind, CargoTarget};
    let mut metadata = read_metadata(&workspace_root()).unwrap();
    check_dependencies(&metadata).unwrap();
    let extra = metadata
        .members()
        .find(|p| p.name == "agentstudio-daemon")
        .unwrap()
        .id
        .clone();
    let libc = metadata
        .packages
        .iter()
        .find(|p| p.name == "libc")
        .unwrap()
        .id
        .clone();
    for kind in [None, Some(DependencyKind::Build)] {
        metadata
            .resolve
            .nodes
            .iter_mut()
            .find(|n| n.id == libc)
            .unwrap()
            .deps
            .push(CargoDependency {
                pkg: extra.clone(),
                dep_kinds: vec![CargoDependencyKind { kind }],
            });
        assert!(
            check_dependencies(&metadata)
                .unwrap_err()
                .contains("unexpected dependency")
        );
        metadata
            .resolve
            .nodes
            .iter_mut()
            .find(|n| n.id == libc)
            .unwrap()
            .deps
            .pop();
    }
    metadata
        .packages
        .iter_mut()
        .find(|p| p.id == libc)
        .unwrap()
        .targets
        .push(CargoTarget {
            kind: vec!["proc-macro".into()],
        });
    assert_eq!(
        check_dependencies(&metadata).unwrap_err(),
        "proc-macro libc"
    );
}

#[test]
fn no_caller_or_extra_direct_dependency() {
    use crate::cargo_metadata_model::ManifestDependency;
    let mut metadata = read_metadata(&workspace_root()).unwrap();
    for kind in [None, Some(DependencyKind::Build), Some(DependencyKind::Dev)] {
        metadata
            .packages
            .iter_mut()
            .find(|p| p.name == AUTH)
            .unwrap()
            .dependencies
            .push(ManifestDependency {
                kind,
                name: LAUNCHER.into(),
                features: vec![],
                rename: Some("alias".into()),
            });
        assert!(
            check_dependencies(&metadata)
                .unwrap_err()
                .contains("depends on launcher")
        );
        metadata
            .packages
            .iter_mut()
            .find(|p| p.name == AUTH)
            .unwrap()
            .dependencies
            .pop();
    }
    metadata
        .packages
        .iter_mut()
        .find(|p| p.name == LAUNCHER)
        .unwrap()
        .dependencies
        .push(ManifestDependency {
            kind: None,
            name: "libc".into(),
            features: vec![],
            rename: None,
        });
    assert!(
        check_dependencies(&metadata)
            .unwrap_err()
            .contains("direct dependencies")
    );
}

#[test]
fn manifest_rejects_each_escape() {
    let valid = "[lints]\nworkspace = true\n";
    check_manifest(valid, false, true).unwrap();
    assert!(check_manifest(valid, true, true).is_err());
    for extra in ["[features]", "[package]\nbuild='custom.rs'"] {
        assert!(check_manifest(&format!("{valid}{extra}"), false, true).is_err());
    }
    assert!(check_manifest("[lints]\nworkspace=false", false, true).is_err());
    assert!(check_manifest("", false, true).is_err());
}
#[test]
fn physical_limits_and_forbidden_tokens() {
    for (launcher, count, lines) in [(true, 3, 350), (false, 2, 250)] {
        let mut sources = vec![String::new(); count];
        sources[0] = "\n".repeat(lines);
        check_sources(&sources, launcher).unwrap();
        sources[0].push('\n');
        assert!(check_sources(&sources, launcher).is_err());
        sources[0].clear();
        sources.push(String::new());
        assert!(check_sources(&sources, launcher).is_err());
    }
    for token in DISALLOWED
        .iter()
        .chain(["# [ allow (", "# [expect(", "#![allow(", "#![expect("].iter())
    {
        assert!(
            check_sources(&[token.to_string()], true).is_err(),
            "{token}"
        );
    }
}
