//! Cargo metadata unifies features across the workspace. Use each isolated tree for
//! activated packages and features, then resolved package IDs for reverse edges.
use crate::cargo_metadata_model::{
    CargoMetadata, CargoPackage, DependencyKind, read_isolated_tree, read_metadata_for_platform,
    workspace_root,
};
use std::collections::{BTreeMap, BTreeSet};
const LINK: &str = "agentstudio-link-core";
const GATEWAY: &str = "agentstudio-gateway-core";
const PROJECTION: &str = "agstui-projection";
const DRIVING: &str = "agstui-driving-core";
const DRIVING_DIRECT: &[&str] = &[
    "state-machine-core",
    "agentstudio-gateway-contract",
    "agentstudio-link-core",
    "futures-util",
    "serde",
    "serde_json",
    "thiserror",
];
const PROJECTION_DIRECT: &[&str] = &[
    "state-machine-core",
    "agentstudio-gateway-contract",
    "switchboard-session-payloads",
    "switchboard-session-calls",
    "serde",
    "serde_json",
    "thiserror",
];
const DIRECT: &[&str] = &[
    "agentstudio-gateway-contract",
    "agentstudio-link-wire",
    "agentstudio-link-core",
    "approval-request-protocol",
    "central-link-protocol",
    "fleet-identity-protocol",
    "fleet-rpc",
    "state-machine-core",
    "switchboard-session-calls",
    "switchboard-session-payloads",
    "workspace-capability-ticket",
    "workspace-ids",
    "bytes",
    "futures-util",
    "serde",
    "serde_json",
    "sha2",
    "thiserror",
    "tokio",
    "tokio-util",
    "uuid",
    "zeroize",
];
const DESKTOP: &[&str] = &[
    "local-peer-auth",
    "agentstudio-router-broker",
    "agstui-launcher",
    "agentstudio-gateway",
    "agentstudio-daemon",
    "agentstudio-link-quiche",
    "agentstudio-test-support",
    "rustix",
    "hyper",
    "hyper-util",
    "http-body-util",
    "tokio-tungstenite",
    "tungstenite",
    "rustls",
    "rustls-platform-verifier",
    "security-framework",
    "security-framework-sys",
    "core-foundation",
    "tokio-quiche",
    "quiche",
    "boring",
    "boring-sys",
    "aws-lc-rs",
    "aws-lc-sys",
    "rcgen",
    "rusqlite",
    "mio",
    "socket2",
    "signal-hook-registry",
    "nix",
];
const LINK_BANS: &[&str] = &[
    "getrandom",
    "libc",
    "core-foundation-sys",
    "chrono",
    "iana-time-zone",
    "tokio",
];
fn banned(core: &str, name: &str) -> bool {
    DESKTOP.contains(&name)
        || ["rustls-", "boring-", "aws-lc-", "hyper-"]
            .iter()
            .any(|p| name.starts_with(p))
        || matches!(core, LINK | PROJECTION | DRIVING) && LINK_BANS.contains(&name)
}
fn check_direct(package: &CargoPackage) -> Result<(), String> {
    if package
        .features
        .keys()
        .any(|key| key.starts_with("fixture-") || key.starts_with("staged-"))
        || package
            .targets
            .iter()
            .any(|target| target.kind.iter().any(|k| k == "custom-build"))
    {
        return Err(format!(
            "{} has platform features or build script",
            package.name
        ));
    }
    let mut names = BTreeSet::new();
    for dep in package
        .dependencies
        .iter()
        .filter(|d| d.kind != Some(DependencyKind::Dev))
    {
        if banned(&package.name, &dep.name) || dep.kind == Some(DependencyKind::Build) {
            return Err(format!("{} directly imports {}", package.name, dep.name));
        }
        if dep.name == "uuid"
            && dep
                .features
                .iter()
                .any(|f| matches!(f.as_str(), "v4" | "v7" | "rng"))
        {
            return Err("uuid generation requested".into());
        }
        names.insert(dep.name.as_str());
    }
    if package.name == GATEWAY && names != DIRECT.iter().copied().collect() {
        return Err(format!("unexpected gateway direct set {names:?}"));
    }
    if package.name == PROJECTION && names != PROJECTION_DIRECT.iter().copied().collect() {
        return Err(format!("unexpected projection direct set {names:?}"));
    }
    if package.name == DRIVING && names != DRIVING_DIRECT.iter().copied().collect() {
        return Err(format!("unexpected driving direct set {names:?}"));
    }
    Ok(())
}
fn isolated_packages<'a>(core: &str, tree: &'a str) -> Result<BTreeSet<&'a str>, String> {
    let mut names = BTreeSet::new();
    for raw in tree.lines() {
        let line = raw.strip_suffix(" (*)").unwrap_or(raw);
        let (label, features) = line
            .strip_suffix(']')
            .and_then(|s| s.rsplit_once(" ["))
            .ok_or_else(|| format!("malformed dependency {raw}"))?;
        let (name, _) = label
            .split_once(" v")
            .ok_or_else(|| format!("missing version {label}"))?;
        if banned(core, name) {
            return Err(format!("{core} reaches {name}"));
        }
        for feature in features.split(',').filter(|f| !f.is_empty()) {
            // Tokio's empty default and implicit proc-macro edge are present in Cargo's feature output.
            if name == "tokio" && !matches!(feature, "default" | "sync" | "macros" | "tokio-macros")
                || matches!(core, LINK | PROJECTION | DRIVING)
                    && name == "uuid"
                    && matches!(feature, "v7" | "v4" | "rng")
            {
                return Err(format!("{core} reaches {name}/{feature}"));
            }
        }
        names.insert(name);
    }
    if !names.contains(core) {
        return Err(format!("tree missing {core}"));
    }
    Ok(names)
}
fn check_graph(metadata: &CargoMetadata, core: &str, tree: &str) -> Result<(), String> {
    let names = isolated_packages(core, tree)?;
    let root = metadata
        .members()
        .find(|p| p.name == core)
        .ok_or_else(|| format!("missing {core}"))?;
    check_direct(root)?;
    let packages: BTreeMap<_, _> = metadata
        .packages
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    let nodes: BTreeMap<_, _> = metadata
        .resolve
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n))
        .collect();
    let mut queue = vec![root.id.as_str()];
    let mut visited = BTreeSet::new();
    let mut foundation = false;
    while let Some(id) = queue.pop() {
        if !visited.insert(id) {
            continue;
        }
        let node = nodes
            .get(id)
            .ok_or_else(|| format!("missing resolved node {id}"))?;
        let parent = packages
            .get(id)
            .ok_or_else(|| format!("missing package {id}"))?;
        for edge in &node.deps {
            if edge.dep_kinds.is_empty() {
                return Err("missing dependency kind".into());
            }
            if edge
                .dep_kinds
                .iter()
                .all(|k| k.kind == Some(DependencyKind::Dev))
            {
                continue;
            }
            let child = *packages
                .get(edge.pkg.as_str())
                .ok_or_else(|| format!("missing {}", edge.pkg))?;
            // An optional dependency enabled only by another workspace package is absent in the isolated tree.
            if !names.contains(child) {
                continue;
            }
            if child == "core-foundation-sys" {
                if *parent != "iana-time-zone" {
                    return Err(format!("{parent} -> {child}"));
                }
                foundation = true;
            }
            queue.push(edge.pkg.as_str());
        }
    }
    if names.contains("core-foundation-sys") && !foundation {
        return Err("foundation ancestry not proved".into());
    }
    Ok(())
}
#[test]
fn locked_portable_closures() -> Result<(), Box<dyn std::error::Error>> {
    let root = workspace_root();
    for triple in [
        "aarch64-apple-ios",
        "x86_64-unknown-linux-gnu",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ] {
        let metadata = read_metadata_for_platform(&root, triple)?;
        for core in [LINK, GATEWAY, PROJECTION, DRIVING] {
            let tree = read_isolated_tree(&root, core, triple)?;
            check_graph(&metadata, core, &tree).map_err(|e| format!("{triple} {core}: {e}"))?;
        }
    }
    Ok(())
}
#[test]
fn a_renamed_direct_libc_is_still_a_direct_dependency() {
    let mut graph = fixture().unwrap();
    let package = graph.packages.first_mut().unwrap();
    check_direct(package).unwrap();
    package
        .dependencies
        .push(crate::cargo_metadata_model::ManifestDependency {
            name: "libc".into(),
            rename: Some("platform".into()),
            features: vec![],
            kind: None,
        });
    assert!(check_direct(package).is_err());
}
#[test]
fn build_only_dependencies_cannot_hide_behind_a_dev_edge() {
    let mut graph = fixture().unwrap();
    let package = graph.packages.first_mut().unwrap();
    for kind in [DependencyKind::Dev, DependencyKind::Build] {
        package
            .dependencies
            .push(crate::cargo_metadata_model::ManifestDependency {
                name: "rustix".into(),
                rename: None,
                features: vec![],
                kind: Some(kind),
            });
        assert_eq!(check_direct(package).is_ok(), kind == DependencyKind::Dev);
    }
}
#[test]
fn transitive_desktop_dependencies_fail_for_all_cores() {
    for name in DESKTOP {
        for core in [LINK, GATEWAY, PROJECTION, DRIVING] {
            let tree = format!("{core} v1 []\nintermediate v1 []\n{name} v1 [] (*)");
            assert!(isolated_packages(core, &tree).unwrap_err().contains(name))
        }
    }
}
#[test]
fn tokio_only_accepts_sync_and_macro_support() {
    for flag in [
        "signal",
        "net",
        "time",
        "fs",
        "process",
        "rt",
        "rt-multi-thread",
        "io-util",
        "full",
        "parking_lot",
    ] {
        let tree = format!("{GATEWAY} v1 []\ntokio v1 [macros,sync,{flag}]");
        assert!(
            isolated_packages(GATEWAY, &tree)
                .unwrap_err()
                .contains(flag)
        );
    }
    isolated_packages(
        GATEWAY,
        &format!("{GATEWAY} v1 []\ntokio v1 [default,macros,sync,tokio-macros]"),
    )
    .unwrap();
}
#[test]
fn link_core_cannot_generate_ids_or_read_time() {
    for name in LINK_BANS {
        assert!(isolated_packages(LINK, &format!("{LINK} v1 []\n{name} v1 []")).is_err())
    }
    for flag in ["v4", "v7", "rng"] {
        assert!(isolated_packages(LINK, &format!("{LINK} v1 []\nuuid v1 [std,{flag}]")).is_err())
    }
    assert!(isolated_packages(LINK, "").is_err());
}
fn fixture() -> serde_json::Result<CargoMetadata> {
    let direct: Vec<_> = DIRECT
        .iter()
        .map(|n| serde_json::json!({"name":n,"kind":null}))
        .collect();
    serde_json::from_value(serde_json::json!({"workspace_members":["root"],"packages":[
{"id":"root","name":GATEWAY,"manifest_path":"Cargo.toml","dependencies":direct},
{"id":"clock","name":"iana-time-zone","manifest_path":"clock/Cargo.toml"},
{"id":"sys","name":"core-foundation-sys","manifest_path":"sys/Cargo.toml"}],
"resolve":{"nodes":[{"id":"root","deps":[{"pkg":"clock","dep_kinds":[{"kind":null}]}]},
{"id":"clock","deps":[{"pkg":"sys","dep_kinds":[{"kind":null}]}]},{"id":"sys","deps":[]}]}}))
}
#[test]
fn foundation_requires_every_reverse_edge_to_come_from_iana_time_zone() {
    let mut graph = fixture().unwrap();
    let tree = format!("{GATEWAY} v1 []\niana-time-zone v1 []\ncore-foundation-sys v1 []");
    check_graph(&graph, GATEWAY, &tree).unwrap();
    graph.resolve.nodes.first_mut().unwrap().deps.push(
        crate::cargo_metadata_model::CargoDependency {
            pkg: "sys".into(),
            dep_kinds: vec![crate::cargo_metadata_model::CargoDependencyKind {
                kind: Some(DependencyKind::Build),
            }],
        },
    );
    assert_eq!(
        check_graph(&graph, GATEWAY, &tree).unwrap_err(),
        format!("{GATEWAY} -> core-foundation-sys")
    );
}

#[test]
fn projection_rejects_missing_and_extra_direct_edges() {
    let mut graph = fixture().unwrap();
    let package = graph.packages.first_mut().unwrap();
    package.name = PROJECTION.into();
    package.dependencies = PROJECTION_DIRECT
        .iter()
        .map(|name| crate::cargo_metadata_model::ManifestDependency {
            name: (*name).into(),
            rename: None,
            features: vec![],
            kind: None,
        })
        .collect();
    check_direct(package).unwrap();
    let mut edge = package.dependencies.pop().unwrap();
    assert!(check_direct(package).is_err());
    edge.name = "agentstudio-gateway-core".into();
    package.dependencies.push(edge);
    assert!(check_direct(package).is_err());
}

#[test]
fn projection_rejects_transitive_time_entropy_and_platform_edges() {
    for name in
        LINK_BANS
            .iter()
            .copied()
            .chain(["rustls-new", "boring-new", "hyper-new", "aws-lc-new"])
    {
        let tree = format!("{PROJECTION} v1 []\n{name} v1 []");
        assert!(
            isolated_packages(PROJECTION, &tree)
                .unwrap_err()
                .contains(name)
        );
    }
    for flag in ["v4", "v7", "rng"] {
        let tree = format!("{PROJECTION} v1 []\nuuid v1 [std,{flag}]");
        assert!(
            isolated_packages(PROJECTION, &tree)
                .unwrap_err()
                .contains(flag)
        );
    }
}
#[test]
fn driving_rejects_missing_and_extra_direct_edges() {
    let mut graph = fixture().unwrap();
    let package = graph.packages.first_mut().unwrap();
    package.name = DRIVING.into();
    package.dependencies = [
        "state-machine-core",
        "agentstudio-link-core",
        "agentstudio-gateway-contract",
        "futures-util",
        "serde",
        "serde_json",
        "thiserror",
    ]
    .into_iter()
    .map(|name| crate::cargo_metadata_model::ManifestDependency {
        name: name.into(),
        rename: None,
        features: vec![],
        kind: None,
    })
    .collect();
    check_direct(package).unwrap();
    let edge = package.dependencies.pop().unwrap();
    assert!(check_direct(package).is_err());
    package.dependencies.push(edge);
    package
        .dependencies
        .push(crate::cargo_metadata_model::ManifestDependency {
            name: "agstui-projection".into(),
            rename: None,
            features: vec![],
            kind: None,
        });
    assert!(check_direct(package).is_err());
}
#[test]
fn driving_rejects_transitive_time_entropy_and_platform_edges() {
    for name in
        LINK_BANS
            .iter()
            .copied()
            .chain(["rustls-new", "boring-new", "hyper-new", "aws-lc-new"])
    {
        let tree = format!("{DRIVING} v1 []\n{name} v1 []");
        assert!(
            isolated_packages(DRIVING, &tree)
                .unwrap_err()
                .contains(name)
        );
    }
    for flag in ["v4", "v7", "rng"] {
        let tree = format!("{DRIVING} v1 []\nuuid v1 [std,{flag}]");
        assert!(
            isolated_packages(DRIVING, &tree)
                .unwrap_err()
                .contains(flag)
        );
    }
}
