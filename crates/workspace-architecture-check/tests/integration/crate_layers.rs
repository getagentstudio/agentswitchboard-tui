//! Normal and build dependencies between workspace crates point down the layer
//! table; dev dependencies are reported and allowed. Every workspace member must
//! declare its layer here, so a new crate cannot arrive unplaced.
use std::collections::{BTreeMap, BTreeSet};

use crate::cargo_metadata_model::{
    CargoDependency, CargoDependencyKind, CargoMetadata, CargoNode, CargoPackage, CargoResolve,
    DependencyKind, read_metadata, workspace_root,
};

/// Each workspace crate and the workspace crates its normal/build edges may reach.
/// The gateway and daemon are siblings above the contract and the link stack.
/// From lowest to highest, the link layers are wire -> core -> quiche.
const LAYER_POLICY: &[(&str, &[&str])] = &[
    ("local-peer-auth", &[]),
    (
        "agentstudio-router-broker",
        &[
            "local-peer-auth",
            "agentstudio-gateway-contract",
            "agentstudio-link-wire",
            "agentstudio-link-core",
        ],
    ),
    ("agstui-launcher", &["local-peer-auth"]),
    ("agstui-projection", &["agentstudio-gateway-contract"]),
    ("agentstudio-gateway-contract", &[]),
    (
        "agentstudio-gateway-core",
        &[
            "agentstudio-gateway-contract",
            "agentstudio-link-wire",
            "agentstudio-link-core",
        ],
    ),
    (
        "agentstudio-gateway",
        &[
            "agentstudio-gateway-core",
            "local-peer-auth",
            "agentstudio-gateway-contract",
            "agentstudio-link-wire",
            "agentstudio-link-core",
            "agentstudio-link-quiche",
            "agentstudio-router-broker",
        ],
    ),
    (
        "agentstudio-daemon",
        &[
            "local-peer-auth",
            "agentstudio-gateway-contract",
            "agentstudio-link-wire",
            "agentstudio-link-core",
            "agentstudio-link-quiche",
            "agentstudio-router-broker",
        ],
    ),
    ("agentstudio-link-wire", &[]),
    ("agentstudio-link-core", &["agentstudio-link-wire"]),
    (
        "agentstudio-link-quiche",
        &["agentstudio-link-wire", "agentstudio-link-core"],
    ),
    ("agentstudio-test-support", &["agentstudio-link-core"]),
    (
        "agstui-driving-core",
        &["agentstudio-gateway-contract", "agentstudio-link-core"],
    ),
    ("workspace-architecture-check", &[]),
];

#[derive(Debug, Eq, PartialEq, thiserror::Error)]
enum LayerViolation {
    #[error("workspace crate {0} has no row in LAYER_POLICY; declare its layer")]
    UnplacedCrate(String),
    #[error("forbidden {kind:?} dependency: {source_name} -> {destination_name}")]
    UpwardEdge {
        source_name: String,
        destination_name: String,
        kind: DependencyKind,
    },
}

/// Workspace-internal edges by kind, keyed by package name.
struct WorkspaceEdges {
    member_names: BTreeSet<String>,
    non_dev_edges: BTreeMap<String, BTreeSet<(String, DependencyKind)>>,
    dev_edges: BTreeMap<String, BTreeSet<String>>,
}

impl WorkspaceEdges {
    fn from_metadata(metadata: &CargoMetadata) -> Self {
        let names: BTreeMap<&str, &str> = metadata
            .packages
            .iter()
            .map(|package| (package.id.as_str(), package.name.as_str()))
            .collect();
        let member_names: BTreeSet<String> = metadata
            .members()
            .map(|package| package.name.clone())
            .collect();
        let mut edges = Self {
            member_names,
            non_dev_edges: BTreeMap::new(),
            dev_edges: BTreeMap::new(),
        };
        for node in &metadata.resolve.nodes {
            let Some(&source) = names.get(node.id.as_str()) else {
                continue;
            };
            for dependency in &node.deps {
                let Some(&destination) = names.get(dependency.pkg.as_str()) else {
                    continue;
                };
                if !edges.member_names.contains(source) || !edges.member_names.contains(destination)
                {
                    continue;
                }
                for kind in &dependency.dep_kinds {
                    match kind.kind.unwrap_or(DependencyKind::Normal) {
                        DependencyKind::Dev => {
                            edges
                                .dev_edges
                                .entry(source.to_owned())
                                .or_default()
                                .insert(destination.to_owned());
                        }
                        kind @ (DependencyKind::Normal | DependencyKind::Build) => {
                            edges
                                .non_dev_edges
                                .entry(source.to_owned())
                                .or_default()
                                .insert((destination.to_owned(), kind));
                        }
                    }
                }
            }
        }
        edges
    }

    fn check_layers(&self, policy: &[(&str, &[&str])]) -> Result<(), LayerViolation> {
        let table: BTreeMap<&str, &[&str]> = policy.iter().copied().collect();
        for member in &self.member_names {
            if !table.contains_key(member.as_str()) {
                return Err(LayerViolation::UnplacedCrate(member.clone()));
            }
        }
        for (source_name, destinations) in &self.non_dev_edges {
            let allowed = table.get(source_name.as_str()).copied().unwrap_or_default();
            for (destination_name, kind) in destinations {
                if !allowed.contains(&destination_name.as_str()) {
                    return Err(LayerViolation::UpwardEdge {
                        source_name: source_name.clone(),
                        destination_name: destination_name.clone(),
                        kind: *kind,
                    });
                }
            }
        }
        Ok(())
    }
}

#[test]
fn workspace_crate_layers_point_downward() -> Result<(), Box<dyn std::error::Error>> {
    let metadata = read_metadata(&workspace_root())?;
    let edges = WorkspaceEdges::from_metadata(&metadata);
    for (source, destinations) in &edges.dev_edges {
        for destination in destinations {
            eprintln!("allowed dev dependency: {source} -> {destination}");
        }
    }
    edges
        .check_layers(LAYER_POLICY)
        .inspect_err(|violation| eprintln!("{violation}"))?;
    Ok(())
}

fn fixture_metadata(
    member_names: &[&str],
    source: &str,
    destination: &str,
    kinds: &[Option<DependencyKind>],
) -> CargoMetadata {
    let packages: Vec<CargoPackage> = member_names
        .iter()
        .map(|name| CargoPackage {
            id: format!("{name}-id"),
            targets: Vec::new(),
            name: (*name).to_owned(),
            license: None,
            license_file: None,
            manifest_path: format!("/workspace/{name}/Cargo.toml").into(),
            dependencies: Vec::new(),
            features: BTreeMap::new(),
        })
        .collect();
    CargoMetadata {
        workspace_members: packages.iter().map(|package| package.id.clone()).collect(),
        packages,
        resolve: CargoResolve {
            nodes: vec![CargoNode {
                id: format!("{source}-id"),
                features: vec![],
                deps: vec![CargoDependency {
                    pkg: format!("{destination}-id"),
                    dep_kinds: kinds
                        .iter()
                        .map(|&kind| CargoDependencyKind { kind })
                        .collect(),
                }],
            }],
        },
    }
}

const STACK: &[&str] = &[
    "agentstudio-gateway-contract",
    "agentstudio-gateway",
    "agentstudio-daemon",
];

#[test]
fn upward_normal_and_build_edges_are_rejected() {
    for kind in [
        None,
        Some(DependencyKind::Normal),
        Some(DependencyKind::Build),
    ] {
        let metadata = fixture_metadata(
            STACK,
            "agentstudio-gateway-contract",
            "agentstudio-gateway",
            &[kind],
        );
        assert_eq!(
            WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
            Err(LayerViolation::UpwardEdge {
                source_name: "agentstudio-gateway-contract".to_owned(),
                destination_name: "agentstudio-gateway".to_owned(),
                kind: kind.unwrap_or(DependencyKind::Normal),
            })
        );
    }
}

#[test]
fn gateway_may_not_depend_on_its_sibling_daemon() {
    let metadata = fixture_metadata(STACK, "agentstudio-gateway", "agentstudio-daemon", &[None]);
    assert_eq!(
        WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
        Err(LayerViolation::UpwardEdge {
            source_name: "agentstudio-gateway".to_owned(),
            destination_name: "agentstudio-daemon".to_owned(),
            kind: DependencyKind::Normal,
        })
    );
}

#[test]
fn downward_and_dev_edges_are_allowed() {
    for (source, destination, kinds) in [
        (
            "agentstudio-daemon",
            "agentstudio-gateway-contract",
            vec![None],
        ),
        (
            "agentstudio-gateway",
            "agentstudio-gateway-contract",
            vec![None],
        ),
        (
            "agentstudio-gateway-contract",
            "agentstudio-daemon",
            vec![Some(DependencyKind::Dev)],
        ),
    ] {
        let metadata = fixture_metadata(STACK, source, destination, &kinds);
        assert_eq!(
            WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
            Ok(()),
            "{source} -> {destination}"
        );
    }
}

#[test]
fn a_dev_edge_does_not_hide_a_build_edge_to_the_same_crate() {
    let metadata = fixture_metadata(
        STACK,
        "agentstudio-gateway-contract",
        "agentstudio-gateway",
        &[Some(DependencyKind::Dev), Some(DependencyKind::Build)],
    );
    assert!(matches!(
        WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
        Err(LayerViolation::UpwardEdge {
            kind: DependencyKind::Build,
            ..
        })
    ));
}

#[test]
fn the_link_machines_may_not_reach_their_transport_adapters() {
    let link_stack = &[
        "agentstudio-link-wire",
        "agentstudio-link-core",
        "agentstudio-link-quiche",
    ];
    for (source, destination) in [
        ("agentstudio-link-core", "agentstudio-link-quiche"),
        ("agentstudio-link-wire", "agentstudio-link-core"),
    ] {
        let metadata = fixture_metadata(link_stack, source, destination, &[None]);
        assert_eq!(
            WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
            Err(LayerViolation::UpwardEdge {
                source_name: source.to_owned(),
                destination_name: destination.to_owned(),
                kind: DependencyKind::Normal,
            }),
            "{source} -> {destination}"
        );
    }
}

#[test]
fn a_member_without_a_layer_row_is_rejected() {
    let metadata = fixture_metadata(
        &["agentstudio-gateway", "agentstudio-session-cache"],
        "agentstudio-gateway",
        "agentstudio-session-cache",
        &[Some(DependencyKind::Dev)],
    );
    assert_eq!(
        WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
        Err(LayerViolation::UnplacedCrate(
            "agentstudio-session-cache".to_owned()
        ))
    );
}

#[test]
fn portable_gateway_rejects_desktop_and_sibling_layers() {
    let core = "agentstudio-gateway-core";
    for destination in [
        "agentstudio-gateway",
        "agentstudio-link-quiche",
        "agentstudio-router-broker",
        "local-peer-auth",
        "agstui-launcher",
        "agentstudio-daemon",
    ] {
        for kind in [DependencyKind::Normal, DependencyKind::Build] {
            let metadata = fixture_metadata(&[core, destination], core, destination, &[Some(kind)]);
            assert_eq!(
                WorkspaceEdges::from_metadata(&metadata).check_layers(LAYER_POLICY),
                Err(LayerViolation::UpwardEdge {
                    source_name: core.into(),
                    destination_name: destination.into(),
                    kind
                })
            );
        }
    }
}

#[test]
fn projection_can_only_reach_the_gateway_contract() {
    let source = "agstui-projection";
    for (destination, _) in LAYER_POLICY {
        if *destination == source {
            continue;
        }
        for kind in [DependencyKind::Normal, DependencyKind::Build] {
            let graph =
                fixture_metadata(&[source, destination], source, destination, &[Some(kind)]);
            let result = WorkspaceEdges::from_metadata(&graph).check_layers(LAYER_POLICY);
            if *destination == "agentstudio-gateway-contract" {
                assert_eq!(result, Ok(()));
            } else {
                assert_eq!(
                    result,
                    Err(LayerViolation::UpwardEdge {
                        source_name: source.into(),
                        destination_name: (*destination).into(),
                        kind
                    })
                );
            }
        }
    }
}
#[test]
fn driving_can_only_reach_the_contract_and_link_core() {
    let source = "agstui-driving-core";
    for (destination, _) in LAYER_POLICY {
        if *destination == source {
            continue;
        }
        for kind in [DependencyKind::Normal, DependencyKind::Build] {
            let graph =
                fixture_metadata(&[source, destination], source, destination, &[Some(kind)]);
            let result = WorkspaceEdges::from_metadata(&graph).check_layers(LAYER_POLICY);
            if matches!(
                *destination,
                "agentstudio-gateway-contract" | "agentstudio-link-core"
            ) {
                assert_eq!(result, Ok(()));
            } else {
                assert_eq!(
                    result,
                    Err(LayerViolation::UpwardEdge {
                        source_name: source.into(),
                        destination_name: (*destination).into(),
                        kind
                    })
                );
            }
        }
    }
}
