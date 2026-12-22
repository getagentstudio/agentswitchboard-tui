//! A `*-test-support` package is reachable only through dev-dependencies, so
//! test helpers never ship in a product build.
use crate::cargo_metadata_model::{
    CargoPackage, DependencyKind, ManifestDependency, read_metadata, workspace_root,
};

fn check_support_dependencies(package: &CargoPackage) -> Result<(), String> {
    if package.name.ends_with("-test-support") {
        return Ok(());
    }
    for dependency in &package.dependencies {
        if dependency.name.ends_with("-test-support")
            && dependency.kind != Some(DependencyKind::Dev)
        {
            return Err(format!(
                "forbidden {:?} test-support dependency: {} -> {}",
                dependency.kind.unwrap_or(DependencyKind::Normal),
                package.name,
                dependency.name
            ));
        }
    }
    Ok(())
}

#[test]
fn workspace_test_support_is_dev_only() -> Result<(), Box<dyn std::error::Error>> {
    let metadata = read_metadata(&workspace_root())?;
    for package in metadata.members() {
        check_support_dependencies(package)?;
    }
    Ok(())
}

#[test]
fn test_support_requires_a_dev_edge() {
    for kind in [
        None,
        Some(DependencyKind::Normal),
        Some(DependencyKind::Build),
        Some(DependencyKind::Dev),
    ] {
        let package = CargoPackage {
            id: "agentstudio-gateway-id".to_owned(),
            targets: Vec::new(),
            name: "agentstudio-gateway".to_owned(),
            license: None,
            license_file: None,
            manifest_path: "/workspace/agentstudio-gateway/Cargo.toml".into(),
            features: Default::default(),
            dependencies: vec![ManifestDependency {
                rename: None,
                features: vec![],
                name: "agentstudio-test-support".to_owned(),
                kind,
            }],
        };
        assert_eq!(
            check_support_dependencies(&package).is_ok(),
            kind == Some(DependencyKind::Dev),
            "{kind:?}"
        );
    }
}
