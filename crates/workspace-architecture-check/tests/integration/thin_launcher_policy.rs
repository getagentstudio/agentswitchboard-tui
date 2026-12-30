use crate::cargo_metadata_model::{CargoMetadata, DependencyKind, read_metadata, workspace_root};
use std::{collections::BTreeSet, fs, path::Path};

// These crates form a strict thin loader. Keep the exact dependency closures
// below and confine unsafe code to audited OS operations in local-peer-auth.
// No extra dependencies, business logic, async runtime, UI, HTTP or protocols.
const LAUNCHER: &str = "agstui-launcher";
const AUTH: &str = "local-peer-auth";
const DISALLOWED: &[&str] = &[
    "spawn_with_fd3",
    "verify_executable_on_disk",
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
    if manifest.contains_key("lib")
        || manifest.contains_key("example")
        || manifest.contains_key("bench")
    {
        return Err("unexpected target".into());
    }
    if let Some(bins) = manifest.get("bin").and_then(toml::Value::as_array)
        && (!launcher
            || bins.len() != 1
            || bins
                .first()
                .and_then(|bin| bin.get("path"))
                .and_then(toml::Value::as_str)
                != Some("src/main.rs"))
    {
        return Err("unexpected binary source".into());
    }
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

fn collect_sources(dir: &Path, sources: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
    for item in fs::read_dir(dir)? {
        let path = item?.path();
        if path.is_symlink() {
            return Err(std::io::Error::other("linked source"));
        }
        if path.is_dir() {
            collect_sources(&path, sources)?
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            sources.push(path)
        }
    }
    Ok(())
}

// Inspect tokens rather than matching comments or strings that resemble a test attachment.
fn scan_tokens(tokens: proc_macro2::TokenStream, expected: &str, attachments: &mut usize) -> Check {
    use proc_macro2::{Delimiter, TokenTree};
    let items: Vec<_> = tokens.into_iter().collect();
    for (i, token) in items.iter().enumerate() {
        let previous = i.checked_sub(1).and_then(|n| items.get(n));
        if let TokenTree::Ident(ident) = token {
            let name = ident.to_string();
            let name = name.trim_start_matches("r#");
            if matches!(name, "vars" | "vars_os") {
                return Err(format!("environment enumeration: {name}"));
            }
            if matches!(name, "include" | "include_str" | "include_bytes")
                && items.get(i + 1).is_some_and(|t| t.to_string() == "!")
            {
                return Err(format!("source inclusion: {name}"));
            }
            if name.ends_with("_test") && previous.is_some_and(|t| t.to_string() == "mod") {
                return Err(format!("unguarded test module {name}"));
            }
        }
        let TokenTree::Group(group) = token else {
            continue;
        };
        if group.delimiter() == Delimiter::Bracket {
            let attr = group
                .stream()
                .to_string()
                .replace(' ', "")
                .replace("r#", "");
            if attr.starts_with("cfg_attr(")
                && ["path=", "allow(", "expect("]
                    .iter()
                    .any(|key| attr.contains(key))
            {
                return Err(format!("conditional policy bypass: {attr}"));
            }
            if attr.starts_with("path=") {
                let Some([hash, cfg, marker, _, keyword, module, end]) =
                    i.checked_sub(3).and_then(|start| items.get(start..i + 4))
                else {
                    return Err("unguarded path".into());
                };
                if attr != format!("path=\"{expected}\"")
                    || hash.to_string() != "#"
                    || marker.to_string() != "#"
                    || cfg.to_string().replace(' ', "") != "[cfg(test)]"
                    || keyword.to_string() != "mod"
                    || module.to_string() != "tests"
                    || end.to_string() != ";"
                {
                    return Err(format!("unexpected path {attr}"));
                }
                *attachments += 1;
            }
        }
        scan_tokens(group.stream(), expected, attachments)?;
    }
    Ok(())
}

fn check_tree(dir: &Path, launcher: bool) -> Check {
    let mut files = vec![];
    collect_sources(dir, &mut files).map_err(|e| e.to_string())?;
    let mut production = vec![];
    let mut attached = BTreeSet::new();
    let mut tests = BTreeSet::new();
    for file in files {
        let relative = file.strip_prefix(dir).map_err(|e| e.to_string())?;
        let text = fs::read_to_string(&file).map_err(|e| e.to_string())?;
        let stem = file
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or("invalid source name")?;
        if relative.parent() != Some(Path::new("src")) {
            let allowed = if launcher {
                "tests/byte_relay_hegel.rs"
            } else {
                "tests/integration/main.rs"
            };
            if relative != Path::new(allowed) {
                return Err(format!("unexpected Rust file {relative:?}"));
            }
            continue;
        }
        if stem.ends_with("_test") {
            tests.insert(file);
            continue;
        }
        let expected = format!("{stem}_test.rs");
        let tokens = text
            .parse()
            .map_err(|_| format!("invalid tokens {relative:?}"))?;
        let mut count = 0;
        scan_tokens(tokens, &expected, &mut count)?;
        if count > 1 {
            return Err("duplicate test attachment".into());
        }
        if count == 1 {
            attached.insert(file.with_file_name(expected));
        }
        // Exempt only the launch clock's exact annotation. Keep its line in the size count.
        let source = if launcher && relative == Path::new("src/main.rs") {
            text.replacen(
                "#[expect(clippy::disallowed_methods, reason = \"T-0368\")]\nfn launch()",
                "\nfn launch()",
                1,
            )
        } else {
            text
        };
        production.push(source);
    }
    if tests != attached {
        return Err(format!(
            "test attachments differ: {tests:?} vs {attached:?}"
        ));
    }
    check_sources(&production, launcher)
}

fn check_sources(files: &[String], launcher: bool) -> Check {
    // Structure governs thinness. Line caps are engineering sanity checks only.
    // They grant no feature budget and never trigger owner escalation.
    // The launcher supplies the UI identity and an explicit environment. Peer auth owns
    // suspended spawn, live identity verification, FD 3 handoff and reaping.
    let (max_files, max_lines) = if launcher { (3, 442) } else { (2, 450) };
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
        check_tree(&dir, name == LAUNCHER).map_err(|e| format!("{name}: {e}"))?;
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
    for (launcher, count, lines) in [(true, 3, 442), (false, 2, 450)] {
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

#[test]
fn source_bypasses_are_rejected() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    fs::create_dir(&src).unwrap();
    let main = src.join("main.rs");
    let checked = || check_tree(root.path(), true);
    let clock = r#"#[expect(clippy::disallowed_methods, reason = "T-0368")]"#;
    fs::write(&main, format!("{clock}\nfn launch() {{}}")).unwrap();
    checked().unwrap();
    for invalid in [
        format!("{clock}\nfn main() {{}}"),
        format!("{clock}\n{clock}\nfn launch() {{}}"),
        format!(
            "{}\nfn launch() {{}}",
            clock.replace("disallowed_methods", "unwrap_used")
        ),
    ] {
        fs::write(&main, &invalid).unwrap();
        assert!(checked().is_err(), "accepted {invalid}");
    }
    for bypass in [
        r#"#[path = "extra_test.rs"] mod extra;"#,
        r#"#[path = "../extra/big.rs"] mod big;"#,
        r#"#[cfg(test)] #[path = "../extra/big.rs"] mod tests;"#,
        r#"include!("../extra/big.rs");"#,
        r#"include_str!("other.rs");"#,
        r#"include_bytes!("other.rs");"#,
        "#![cfg_attr(all(), expect(clippy::unwrap_used))]",
        "#[cfg_attr(any(),allow(dead_code))] fn entry() {}",
        "use std::env::{vars};",
        "use std::env::{self, vars_os as list};",
        "mod main_test;",
    ] {
        fs::write(&main, bypass).unwrap();
        assert!(checked().is_err(), "accepted {bypass}");
    }
    fs::write(&main, "fn main() {}").unwrap();
    checked().unwrap();
    fs::write(src.join("main_test.rs"), "").unwrap();
    assert!(checked().unwrap_err().contains("attachments"));
    fs::write(&main, r#"#[cfg(test)] #[path="main_test.rs"] mod tests;"#).unwrap();
    checked().unwrap();
    fs::create_dir(root.path().join("extra")).unwrap();
    fs::write(root.path().join("extra/big.rs"), "").unwrap();
    assert!(checked().unwrap_err().contains("unexpected Rust file"));
}
