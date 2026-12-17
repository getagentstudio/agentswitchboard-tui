use std::collections::BTreeSet;

use super::{TargetSelector, WorkspaceMetadata, workspace_targets, workspace_targets_for};

#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "Assert the contract; propagate fixture errors."
)]
fn metadata_selects_members_libs_and_all_bin_only_targets() -> Result<(), serde_json::Error> {
    let metadata: WorkspaceMetadata = serde_json::from_str(
        r#"{
  "workspace_members":["lib-id","bin-id","cdylib-id"],
  "packages":[
    {"id":"external-id","name":"external","targets":[{"name":"external","kind":["lib"]}]},
    {"id":"lib-id","name":"library","targets":[
      {"name":"library","kind":["lib"]},
      {"name":"other-bin","kind":["bin"]},
      {"name":"example","kind":["example"]}]},
    {"id":"bin-id","name":"bin-only","targets":[
      {"name":"first-bin","kind":["bin"]},
      {"name":"second-bin","kind":["bin"]},
      {"name":"integration","kind":["test"]}]},
    {"id":"cdylib-id","name":"cdylib","targets":[{"name":"dynamic","kind":["cdylib"]}]}
  ]
}"#,
    )?;
    let targets = workspace_targets(metadata);
    let summary: Vec<_> = targets
        .iter()
        .map(|target| {
            (
                target.package_name.as_str(),
                target.crate_name.as_str(),
                match &target.selector {
                    TargetSelector::Library => "lib",
                    TargetSelector::Binary(name) => name,
                },
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("bin-only", "first_bin", "first-bin"),
            ("bin-only", "second_bin", "second-bin"),
            ("cdylib", "dynamic", "lib"),
            ("library", "library", "lib"),
        ]
    );
    Ok(())
}

#[test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "Assert the contract; propagate fixture errors."
)]
fn package_filter_selects_requested_members_and_rejects_unknown_names()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = r#"{
  "workspace_members":["lib-id","bin-id"],
  "packages":[
    {"id":"lib-id","name":"library","targets":[{"name":"library","kind":["lib"]}]},
    {"id":"bin-id","name":"bin-only","targets":[{"name":"first-bin","kind":["bin"]}]}
  ]
}"#;
    let selected = BTreeSet::from(["bin-only".to_owned()]);
    let targets = workspace_targets_for(serde_json::from_str(fixture)?, Some(&selected))?;
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].package_name, "bin-only");

    let unknown = BTreeSet::from(["bin-only".to_owned(), "does-not-exist".to_owned()]);
    let error = workspace_targets_for(serde_json::from_str(fixture)?, Some(&unknown))
        .err()
        .ok_or("unknown package filter must fail")?;
    assert!(
        matches!(error, crate::ArchitectureError::UnknownPackages(ref names) if names == "does-not-exist"),
        "unexpected error: {error}"
    );
    Ok(())
}
