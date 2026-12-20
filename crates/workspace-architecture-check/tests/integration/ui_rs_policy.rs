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
                assert!(deps.contains("opencode-tui") && deps.contains("opencode-plugin"))
            }
            name => panic!("unclassified UI crate {name}"),
        }
    }
    assert_eq!(checked, BTreeSet::from(["opencode-tui", "opencode-plugin"]));
}

fn check_source(path: &Path, env_allowed: bool) {
    let source = fs::read_to_string(path).unwrap();
    let syntax = syn::parse_file(&source).unwrap();
    let mut policy = Purity {
        env_allowed,
        violations: vec![],
    };
    syn::visit::Visit::visit_file(&mut policy, &syntax);
    assert!(
        policy.violations.is_empty(),
        "{}: {:?}",
        path.display(),
        policy.violations
    );
}
struct Purity {
    env_allowed: bool,
    violations: Vec<String>,
}
impl Purity {
    fn check(&mut self, path: String) {
        if path.contains("SystemTime::now")
            || path.contains("Instant::now")
            || path.contains("tokio::time::sleep")
            || path.split("::").any(|s| s == "ring")
            || (!self.env_allowed && path.contains("std::env"))
        {
            self.violations.push(path);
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

#[test]
fn ui_rs_di_purity_and_no_direct_ring() {
    for package in fs::read_dir(workspace().join("crates")).unwrap() {
        let package = package.unwrap().path();
        if !package.is_dir() {
            continue;
        }
        let mut count = 0;
        for entry in fs::read_dir(package.join("src")).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().and_then(|v| v.to_str()).unwrap();
            if !name.ends_with(".rs") || name.ends_with("_test.rs") {
                continue;
            }
            let env_allowed = package.ends_with("agstui-native-ui")
                && matches!(
                    name,
                    "main.rs" | "process_hardening.rs" | "cli_arguments.rs"
                );
            check_source(&path, env_allowed);
            count += 1;
        }
        assert!(count > 0);
    }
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
