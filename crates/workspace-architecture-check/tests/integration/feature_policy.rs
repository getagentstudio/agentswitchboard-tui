//! Fixture authority cannot enter a normal build through Cargo feature unification.
use crate::cargo_metadata_model::{CargoPackage, DependencyKind, read_metadata, workspace_root};

fn forbidden_feature(package: &CargoPackage) -> Option<&str> {
    for dep in &package.dependencies {
        let name = dep.rename.as_ref().unwrap_or(&dep.name);
        let forwarded = package.features.values().flatten().filter_map(|feature| {
            let (edge, flag) = feature.split_once('/')?;
            (edge.trim_end_matches('?') == name).then_some(flag)
        });
        for flag in dep.features.iter().map(String::as_str).chain(forwarded) {
            if ((flag.starts_with("staged-") || flag.starts_with("fixture-"))
                && dep.kind != Some(DependencyKind::Dev))
                || (dep.name == "tokio-quiche" && flag == "capture_keylogs")
            {
                return Some(flag);
            }
        }
    }
    let mut pending = vec!["default"];
    let mut visited = std::collections::BTreeSet::new();
    while let Some(feature) = pending.pop() {
        if feature.starts_with("staged-") || feature.starts_with("fixture-") {
            return Some(feature);
        }
        if visited.insert(feature)
            && let Some(children) = package.features.get(feature)
        {
            pending.extend(children.iter().map(String::as_str));
        }
    }
    None
}

#[test]
fn production_edges_exclude_fixture_authority_and_tls_key_capture() {
    let graph = read_metadata(&workspace_root()).unwrap();
    for member in graph.members() {
        assert_eq!(forbidden_feature(member), None, "{}", member.name);
    }
    let mut checked = false;
    for package in graph
        .packages
        .iter()
        .filter(|pkg| pkg.name == "tokio-quiche")
    {
        let resolved = graph
            .resolve
            .nodes
            .iter()
            .find(|node| node.id == package.id)
            .expect("missing tokio-quiche resolution");
        assert!(
            !resolved
                .features
                .iter()
                .any(|feature| feature == "capture_keylogs")
        );
        checked = true;
    }
    assert!(checked);
}

#[test]
fn resolved_rustls_enables_prefer_post_quantum_without_ring_or_fips() {
    let graph = read_metadata(&workspace_root()).unwrap();
    // A locked package alone does not show which provider either crate enables.
    let check_features = |name: &str, required: &[&str], forbidden: &[&str]| {
        let mut checked = false;
        for package in graph.packages.iter().filter(|pkg| pkg.name == name) {
            let resolved = graph
                .resolve
                .nodes
                .iter()
                .find(|node| node.id == package.id)
                .unwrap_or_else(|| panic!("missing resolution for {}", package.id));
            let enabled = |flag: &str| resolved.features.iter().any(|feature| feature == flag);
            for flag in required {
                assert!(enabled(flag), "{} missing {flag}", package.id);
            }
            for flag in forbidden {
                assert!(!enabled(flag), "{} enables {flag}", package.id);
            }
            checked = true;
        }
        assert!(checked, "no resolved {name} package");
    };
    check_features(
        "rustls",
        &["aws_lc_rs", "prefer-post-quantum"],
        &["ring", "fips"],
    );
    check_features("rustls-webpki", &["aws-lc-rs"], &["ring"]);
}

#[test]
fn detects_direct_and_forwarded_features_even_under_aliases() {
    for (kind, name, flag, blocked) in [
        (None, "daemon", "staged-authority", true),
        (None, "broker", "fixture-broker", true),
        (Some("build"), "broker", "fixture-broker", true),
        (Some("dev"), "broker", "fixture-broker", false),
        (Some("dev"), "daemon", "staged-bearer-file", false),
        (Some("dev"), "tokio-quiche", "capture_keylogs", true),
        (Some("build"), "daemon", "staged-bearer-file", true),
        (None, "tokio-quiche", "normal", false),
    ] {
        let mut package: CargoPackage = serde_json::from_value(serde_json::json!({
           "id":"caller","name":"caller","manifest_path":"Cargo.toml",
           "dependencies":[{"name":name,"kind":kind,"rename":"alias","features":[flag]}]
        }))
        .unwrap();
        assert_eq!(forbidden_feature(&package), blocked.then_some(flag));
        package.dependencies[0].features.clear();
        package
            .features
            .insert("optional".into(), vec![format!("alias?/{flag}")]);
        assert_eq!(forbidden_feature(&package), blocked.then_some(flag));
    }
}
