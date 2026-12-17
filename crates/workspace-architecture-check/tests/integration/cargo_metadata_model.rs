//! The subset of `cargo metadata` the policies read, and how to read it.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

#[derive(Deserialize)]
pub struct CargoMetadata {
    pub packages: Vec<CargoPackage>,
    pub workspace_members: BTreeSet<String>,
    pub resolve: CargoResolve,
}

#[derive(Deserialize)]
pub struct CargoPackage {
    #[serde(default)]
    pub targets: Vec<CargoTarget>,
    pub id: String,
    pub name: String,
    pub manifest_path: PathBuf,
    #[serde(default)]
    pub features: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub dependencies: Vec<ManifestDependency>,
}

#[derive(Deserialize)]
pub struct CargoTarget {
    pub kind: Vec<String>,
}

#[derive(Deserialize)]
pub struct ManifestDependency {
    pub rename: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
    pub name: String,
    pub kind: Option<DependencyKind>,
}

#[derive(Deserialize)]
pub struct CargoResolve {
    pub nodes: Vec<CargoNode>,
}

#[derive(Deserialize)]
pub struct CargoNode {
    #[serde(default)]
    pub features: Vec<String>,
    pub id: String,
    pub deps: Vec<CargoDependency>,
}

#[derive(Deserialize)]
pub struct CargoDependency {
    pub pkg: String,
    pub dep_kinds: Vec<CargoDependencyKind>,
}

#[derive(Deserialize)]
pub struct CargoDependencyKind {
    pub kind: Option<DependencyKind>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "lowercase")]
pub enum DependencyKind {
    Normal,
    Build,
    Dev,
}

impl CargoMetadata {
    pub fn members(&self) -> impl Iterator<Item = &CargoPackage> {
        self.packages
            .iter()
            .filter(|package| self.workspace_members.contains(&package.id))
    }
}

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Resolved, locked metadata for the workspace at `root`.
pub fn read_metadata(root: &Path) -> Result<CargoMetadata, Box<dyn std::error::Error>> {
    let output = Command::new("cargo")
        .args(["metadata", "--locked", "--format-version", "1"])
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}
