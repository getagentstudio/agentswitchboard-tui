//! Workspace architecture cases: crate layers, manifest standards, test-support
//! ownership, the source-file policy and the (tool-dependent) module-cycle ratchet.

mod cargo_metadata_model;
mod crate_layers;
mod di_purity_policy;
mod feature_policy;
mod manifest_standards;
mod module_cycles;
mod portable_core_policy;
mod portable_syntax;
mod source_file_limits;
mod test_support_policy;
mod thin_launcher_policy;
#[cfg(test)]
mod ui_rs_policy;
