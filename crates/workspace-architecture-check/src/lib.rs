//! Workspace architecture checks: the module-cycle ratchet and the
//! source-file policy (file size and module file names).
//!
//! The cycle ratchet is a best-effort reading of cargo-modules' resolved item
//! dependencies. It observes default-feature, native lib targets (bins for
//! bin-only packages). Fully qualified body paths and `super::` paths can be
//! missed by cargo-modules. Inherent methods are attributed to their type's item
//! path, which need not be the source module containing the implementation.

mod cycle_baseline;
mod dependency_graph;
mod error;
mod source_file_policy;
mod workspace_scan;

pub use cycle_baseline::{CycleBaseline, PackageGraphs, RatchetViolation};
pub use dependency_graph::{ItemEdge, ModuleEdge, ModuleGraph, parse_use_edges};
pub use error::ArchitectureError;
pub use source_file_policy::{
    MAXIMUM_PHYSICAL_LINES, SourceFileReport, SourceFileViolation, check_source_file,
    check_workspace_sources, count_physical_lines,
};
pub use workspace_scan::{WorkspaceScan, scan_workspace, scan_workspace_for_packages};
