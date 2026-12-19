# workspace-architecture-check tests

```sh
cargo gc nextest run -p workspace-architecture-check
cargo gc nextest run -p workspace-architecture-check --run-ignored only   # needs cargo-modules 0.28.0
```

`integration/main.rs` is the one integration target. Its modules:

- `crate_layers` — normal/build edges between workspace crates follow the layer
  table; every member has a row. Synthetic metadata covers upward, downward,
  dev, mixed dev+build edges and an unplaced crate.
- `portable_core_policy` checks direct dependencies and locked normal/build closures on iOS, Linux and macOS, including isolated Tokio and UUID features.
- `di_purity_policy` checks both cores for platform access, test attachment mistakes and build scripts. It checks external endpoint implementations for staged-only compilation.
- `manifest_standards` — every member sets `[lints] workspace = true` and
  `autotests = false`.
- `test_support_policy` — `*-test-support` dependencies are dev-only.
- `source_file_limits` — the source-file policy over this repository, plus
  throwaway Git repositories showing the inventory includes tracked and new
  sources, excludes ignored ones, and fails closed.
- `module_cycles` — the cargo-modules cycle ratchet (ignored by default; see
  [architecture/README.md](../../../architecture/README.md)).

`cargo_metadata_model` holds the shared `cargo metadata` subset. Library unit
tests stay colocated with their implementations in `src/*_test.rs`.
`fixtures/planted-cycle` is a standalone crate outside the workspace and the
cycle ratchet's permanent negative control.
