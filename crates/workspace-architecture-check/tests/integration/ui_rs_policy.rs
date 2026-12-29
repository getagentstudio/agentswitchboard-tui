use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use workspace_architecture_check::scan_workspace;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui-rs")
}
use super::cargo_metadata_model::{CargoMetadata, DependencyKind};
use super::manifest_standards::valid_member_license;
#[derive(Deserialize)]
struct Manifest {
    package: Settings,
    lints: Lints,
}
#[derive(Deserialize)]
struct Settings {
    autotests: bool,
}
#[derive(Deserialize)]
struct Lints {
    workspace: bool,
}

#[test]
fn ui_rs_crate_layer_boundaries() {
    let output = Command::new("cargo")
        .current_dir(workspace().parent().unwrap())
        .args([
            "metadata",
            "--manifest-path",
            "ui-rs/Cargo.toml",
            "--format-version",
            "1",
            "--locked",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: CargoMetadata = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(metadata.workspace_members.len(), 3);
    let mut checked = BTreeSet::new();
    for package in &metadata.packages {
        if matches!(package.name.as_str(), "opencode-tui" | "opencode-plugin") {
            let node = metadata
                .resolve
                .nodes
                .iter()
                .find(|n| n.id == package.id)
                .unwrap();
            assert!(
                !node
                    .features
                    .iter()
                    .any(|f| matches!(f.as_str(), "ts" | "script")),
                "{} {:?}",
                package.name,
                node.features
            );
            checked.insert(package.name.as_str());
        }
        assert!(!package.name.starts_with("psychoscript"));
        if !metadata.workspace_members.contains(&package.id) {
            continue;
        }
        assert!(
            valid_member_license(package.license.as_deref(), package.license_file.as_deref()),
            "{}: expected Apache-2.0 without license-file",
            package.name
        );
        let manifest: Manifest =
            toml::from_str(&fs::read_to_string(&package.manifest_path).unwrap()).unwrap();
        assert!(
            !manifest.package.autotests && manifest.lints.workspace,
            "{}",
            package.name
        );
        let deps: BTreeSet<_> = package
            .dependencies
            .iter()
            .filter(|d| d.kind != Some(DependencyKind::Dev))
            .map(|d| d.name.as_str())
            .collect();
        assert!(!deps.contains("ring"));
        match package.name.as_str() {
            "agstui-switchboard-plugin" => assert_eq!(
                deps,
                BTreeSet::from([
                    "opencode-plugin-abi",
                    "state-machine-core",
                    "agstui-driving-core",
                    "agstui-projection",
                    "agentstudio-gateway-contract"
                ])
            ),
            "agstui-opencode-transport" => {
                for forbidden in [
                    "agstui-switchboard-plugin",
                    "agstui-native-ui",
                    "opentui",
                    "opencode-plugin",
                    "opencode-tui",
                    "local-peer-auth",
                ] {
                    assert!(!deps.contains(forbidden), "{forbidden}");
                }
            }
            "agstui-native-ui" => {
                assert!(deps.contains("opencode-tui") && deps.contains("opencode-plugin"));
                for forbidden in [
                    "agentstudio-link-quiche",
                    "agentstudio-router-broker",
                    "security-framework",
                    "keyring",
                    "reqwest",
                    "aws-lc-rs",
                    "boring",
                ] {
                    assert!(!deps.contains(forbidden), "{forbidden}");
                }
            }
            name => panic!("unclassified UI crate {name}"),
        }
    }
    assert_eq!(checked, BTreeSet::from(["opencode-tui", "opencode-plugin"]));
}

fn check_source(path: &Path, native_src: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source = fs::read_to_string(path)?;
    let syntax = syn::parse_file(&source)?;
    let mut policy = Purity {
        env_allowed: ["main.rs", "process_hardening.rs", "cli_arguments.rs"]
            .iter()
            .any(|file| path == native_src.join(file)),
        clock_allowed: path == native_src.join("system_link_clock.rs"),
        violations: vec![],
    };
    syn::visit::Visit::visit_file(&mut policy, &syntax);
    if !policy.violations.is_empty() {
        return Err(format!("{}: {:?}", path.display(), policy.violations).into());
    }
    Ok(())
}
struct Purity {
    env_allowed: bool,
    clock_allowed: bool,
    violations: Vec<String>,
}
impl Purity {
    fn check(&mut self, path: String) {
        let parts: Vec<_> = path.split("::").collect();
        let pair = |a, b| parts.windows(2).any(|w| w == [a, b]);
        if pair("SystemTime", "now")
            || pair("Instant", "now")
            || pair("time", "sleep")
            || pair("thread", "sleep")
            || parts.contains(&"ring")
            || (!self.clock_allowed
                && (parts.contains(&"clock_gettime") || pair("futures_timer", "Delay")))
            || (!self.env_allowed && pair("std", "env"))
        {
            self.violations.push(path);
        }
    }
    fn macro_paths(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::TokenTree;
        let mut path = String::new();
        for token in tokens {
            match token {
                TokenTree::Ident(name) => {
                    if !path.ends_with("::") {
                        path.clear();
                    }
                    path.push_str(&name.to_string());
                    self.check(path.clone());
                }
                TokenTree::Punct(p) if p.as_char() == ':' => path.push(':'),
                TokenTree::Group(group) => {
                    path.clear();
                    self.macro_paths(group.stream());
                }
                _ => path.clear(),
            }
        }
    }
    fn imports(&mut self, prefix: &str, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(p) => self.imports(&format!("{prefix}{}::", p.ident), &p.tree),
            syn::UseTree::Group(g) => {
                for item in &g.items {
                    self.imports(prefix, item);
                }
            }
            syn::UseTree::Name(n) => self.check(format!("{prefix}{}", n.ident)),
            syn::UseTree::Rename(n) => self.check(format!("{prefix}{}", n.ident)),
            syn::UseTree::Glob(_) => self.check(prefix.into()),
        }
    }
}
impl<'ast> syn::visit::Visit<'ast> for Purity {
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.macro_paths(mac.tokens.clone());
        syn::visit::visit_macro(self, mac);
    }
    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.check(
            path.segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::"),
        );
        syn::visit::visit_path(self, path);
    }
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.imports("", &item.tree);
    }
}

fn check_tree(path: &Path, native_src: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_symlink() {
        return Err(format!("symlink at {}", path.display()).into());
    }
    if kind.is_dir() {
        return fs::read_dir(path)?
            .map(|e| check_tree(&e?.path(), native_src))
            .sum();
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid source filename")?;
    if name.ends_with(".rs") && !name.ends_with("_test.rs") {
        check_source(path, native_src)?;
        return Ok(1);
    }
    Ok(0)
}

#[test]
fn ui_rs_di_purity_and_no_direct_ring() {
    let crates = workspace().join("crates");
    let native_src = crates.join("agstui-native-ui/src");
    for package in fs::read_dir(crates).unwrap() {
        let package = package.unwrap();
        let kind = package.file_type().unwrap();
        assert!(
            !kind.is_symlink(),
            "symlink at {}",
            package.path().display()
        );
        if kind.is_dir() {
            assert!(check_tree(&package.path().join("src"), &native_src).unwrap() > 0);
        }
    }
}

#[test]
fn ui_rs_forbidden_paths_include_nested_macro_arguments() {
    for path in [
        "std::thread::sleep",
        "thread::sleep",
        "tokio::time::sleep",
        "time::sleep",
        "SystemTime::now",
        "Instant::now",
        "ring",
        "rustix::time::clock_gettime",
        "clock_gettime",
        "futures_timer::Delay",
    ] {
        for body in [
            format!("{path}();"),
            format!("tokio::select! {{ _ = outer!({path}()) => {{}} }}"),
        ] {
            let syntax = syn::parse_file(&format!("fn example() {{ {body} }}")).unwrap();
            let mut policy = Purity {
                env_allowed: false,
                clock_allowed: false,
                violations: vec![],
            };
            syn::visit::Visit::visit_file(&mut policy, &syntax);
            assert!(policy.violations.iter().any(|p| p == path), "{body}");
        }
    }
}

#[test]
fn ui_rs_nested_source_cannot_borrow_the_clock_exception() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("nested");
    fs::create_dir(&nested).unwrap();
    fs::write(
        nested.join("system_link_clock.rs"),
        "fn read() { clock_gettime(); }",
    )
    .unwrap();
    assert!(
        check_tree(dir.path(), dir.path())
            .unwrap_err()
            .to_string()
            .contains("clock_gettime")
    );
}

#[cfg(unix)]
#[test]
fn ui_rs_refuses_nested_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
    assert!(
        check_tree(dir.path(), dir.path())
            .unwrap_err()
            .to_string()
            .contains("symlink at")
    );
}

#[test]
#[ignore = "requires cargo-modules 0.28.0"]
fn ui_rs_module_cycles_are_zero() {
    let scan = scan_workspace(
        &workspace().canonicalize().unwrap(),
        std::num::NonZeroUsize::MIN,
    )
    .unwrap();
    assert_eq!(scan.packages.len(), 3);
    for (package, graphs) in scan.packages {
        assert!(!graphs.is_empty());
        for graph in graphs {
            assert_eq!(
                graph.cycle_components(),
                Vec::<Vec<String>>::new(),
                "{package}"
            );
        }
    }
}
