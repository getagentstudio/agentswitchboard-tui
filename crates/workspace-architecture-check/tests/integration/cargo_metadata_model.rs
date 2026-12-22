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
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub license_file: Option<String>,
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
        .env("CARGO_TERM_COLOR", "never")
        .args([
            "metadata",
            "--color",
            "never",
            "--locked",
            "--format-version",
            "1",
        ])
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

fn cargo_report(root: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new("cargo")
        .env("CARGO_TERM_COLOR", "never")
        .args(args)
        .current_dir(root)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "cargo {args:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?)
}
pub fn read_metadata_for_platform(
    root: &Path,
    triple: &str,
) -> Result<CargoMetadata, Box<dyn std::error::Error>> {
    let report = cargo_report(
        root,
        &[
            "metadata",
            "--color",
            "never",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            triple,
        ],
    )?;
    Ok(serde_json::from_str(&report)?)
}
pub fn read_isolated_tree(
    root: &Path,
    package: &str,
    triple: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    cargo_report(
        root,
        &[
            "tree",
            "--color",
            "never",
            "--locked",
            "--target",
            triple,
            "-e",
            "normal,build",
            "-p",
            package,
            "--prefix",
            "none",
            "--format",
            "{p} [{f}]",
        ],
    )
}
