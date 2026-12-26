# AUTOMATIONS.md

The index of automated checks in this repository: what each proves, what it
leaves to local proof, how a failure shows, and which skill owns diagnosis and
repair. Procedures live in the skills and [REVIEW.md](REVIEW.md), not here.

The `Validate changes` workflow in `.github/workflows/ci.yml` runs all four
jobs in parallel on every pull request and every push to `main`: `rust-checks`,
`rust-tests`, `typescript` and `rust-ui`. All jobs run on Linux. Signed Apple
Silicon builds, compiled TUI journeys and other checks that require the
Developer ID need local proof through `verify-agentswitchboard-tui`.

All jobs default to GitHub Free `ubuntu-latest`. To speed up `boring-sys` and
other Rust builds, set the repository or organization variable `TUI_RUST_RUNNER`
to `blacksmith-4vcpu-ubuntu-2404` or `blacksmith-8vcpu-ubuntu-2404` on
Blacksmith Free. Both Rust jobs use `vars.TUI_RUST_RUNNER` for
same-repository PRs and pushes to `main`. External fork PRs, `typescript` and
`rust-ui` always use `ubuntu-latest`. Clear the variable to restore the default.

The `ci-${{ github.ref }}` concurrency group uses
`cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}`. New PR runs
cancel older runs for the same PR. A push to `main` lets the running workflow
finish saving its caches.

CI sets `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0` and
`CARGO_INCREMENTAL=0` to reduce build output. Each Rust cache has one writer,
which saves only on successful pushes to `main`. `rust-checks` saves `ci-rust`
and `rust-tests` saves `ci-rust-tests`. The separate test cache lets PRs reuse
dependencies compiled for test binaries. The `typescript` Bun setup step
disables caching.

| Workflow and job | Trigger | Evidence and limits | Failure signal | Owning skills |
| --- | --- | --- | --- | --- |
| `ci.yml` · `rust-checks` | Every PR and `main` push | Formatting, workspace Clippy with 34 denied lints, feature checks for `test-support`, `staged-bearer-file` and `fixture-broker`, the module-cycle ratchet and `cargo deny check`. Locked Cargo check and Clippy cover `agentstudio-link-core`, `agentstudio-gateway-core`, `agstui-projection` and `agstui-driving-core` on `aarch64-apple-ios`. Native linking and device execution remain separate. | Failing step names the file, lint, cycle or advisory | `sunstack-review-checks`, `review-agentswitchboard-tui`, `debug-investigation` |
| `ci.yml` · `rust-tests` | Every PR and `main` push | Builds default, staged and fixture gateways. Runs locked Nextest suites for the workspace (Tier 1–3 and architecture policies, including portable cores), default gateway peer refusal, link simulations, staged daemon and gateway journeys, broker fixtures and release-profile isolation. Installs `aarch64-apple-ios` for portable-core checks. | Failing build, test, policy or required test filter | `sunstack-review-checks`, `review-agentswitchboard-tui`, `debug-investigation` |
| `ci.yml` · `typescript` | Every PR and `main` push | Frozen root Bun install, `bun test` for verification and tooling, and credential-free review checks with pnpm. | Failed step names the suite | `review-agentswitchboard-tui`, `sunstack-review-checks` |
| `ci.yml` · `rust-ui` | Every PR and `main` push | Stage OpenTUI, format, check the plugin independently, verify release licenses, lint and test the native workspace, verify the tree-sitter-hcl pin and run cargo deny. | Failed build, test, pin or dependency check | `review-agentswitchboard-tui` |

## Local commands

Run from the repository root. Use `mbx` for builds and tests on macOS with
mise and mbx installed; otherwise use `cargo gc` as shown below. The
TypeScript verification drivers use `cargo gc` to prune stale build output when
`cargo-gc` is on `PATH` and fall back to plain `cargo` when it is absent. On an
Apple Silicon Mac, `scripts/tooling/cargo_debug_signing_runner.sh` signs each
Cargo test or run executable before launch.

| Purpose | Command | Proves |
| --- | --- | --- |
| Rust format | `cargo gc fmt --all -- --check` | Formatting only |
| Rust lints | `cargo gc clippy --workspace --all-targets -- -D warnings` | The workspace lint set, tests included |
| Rust tests | `cargo gc nextest run --workspace` | Default-build Tier 1–3 behaviour, production refusals, plus the mechanical architecture policies |
| Staged daemon & CLI journeys | `cargo gc nextest run -p agentstudio-daemon --features staged-bearer-file` | Staged-only daemon authority suites (`central_machine_link_test`, `cli_live_link`, `cli_central_feeds`, `cli_person_authority_*`, `cli_gateway_redial`) |
| RAM-only identity and QUIC | `cargo gc nextest run -p agentstudio-link-quiche --features test-support --locked` | ML-DSA-65 on real loopback sockets, TLS 1.3 with X25519MLKEM768, classical-only refusal, connection cap, shutdown and the separate simulation and peer suites |
| Staged gateway | `cargo gc clippy -p agentstudio-gateway --features staged-bearer-file --all-targets --locked -- -D warnings` and `cargo gc nextest run -p agentstudio-gateway --features staged-bearer-file --locked` | Synthetic file credentials, loopback Person-Link exchanges, replay, cancellation and HTTP refusal handling |
| Native Rust UI | Set `OPENTUI_LIB_DIR` to the staged OpenTUI directory. Run `cargo fmt --manifest-path ui-rs/Cargo.toml --all -- --check`, `cargo gc check --manifest-path ui-rs/Cargo.toml -p agstui-switchboard-plugin --locked`, `cargo gc clippy --manifest-path ui-rs/Cargo.toml --workspace --all-targets --locked -- -D warnings` and `cargo gc nextest run --manifest-path ui-rs/Cargo.toml --workspace --locked` | Standalone plugin, transport and native UI tests on the staged library |
| UI dependency and release license checks | `cargo deny --manifest-path ui-rs/Cargo.toml check` and `bun run scripts/tooling/verify-release-licenses.ts --mode ci` | UI dependencies and release notice checks for CI. Release artifact verification remains separate. |
| Architecture policies only | `cargo gc nextest run -p workspace-architecture-check` | File size ≤ 600, no single-word module files, crate layers, lint inheritance, `autotests = false`, dev-only test support, thin-launcher dependency-closure/LOC/forbidden-pattern ratchets |
| Portable cores | `cargo gc nextest run -p workspace-architecture-check --locked` | `portable_core_policy` checks locked iOS, Linux and macOS dependency graphs and isolated features. `di_purity_policy` checks source, test attachments, build scripts and staging gates. |
| Module-cycle ratchet | `cargo gc nextest run -p workspace-architecture-check --run-ignored only` | No new or grown module cycle (needs cargo-modules 0.28.0) |
| Bless a shrunk cycle baseline | `ARCHITECTURE_BLESS=1 cargo gc nextest run -p workspace-architecture-check --run-ignored only` | Rewrites `architecture/module-cycle-baseline.json`; refuses growth |
| Dependency policy | `cargo deny check` | Advisories, licenses, bans, sources |
| TypeScript tests | `bun test` | Tooling and verification-apparatus tests |
| Review checks (judged R001–R003) | `node review/src/review-checks.ts --base <rev> --head <rev>` after `pnpm --dir review install --frozen-lockfile` | Nudges only; needs `OPENROUTER_API_KEY` for judged pieces |
| Review apparatus | `pnpm --dir review run check`, `lint`, `format:check`, `test` | The runner itself, credential-free |
| Signed native picker chain | `bun scripts/verification/tui/verify-p2-1-launcher-gateway-chain.ts --out <abs dir>` | Two native panes use the signed fixture relay and shared gateway. Check session switching, isolation and wrong-pin refusal. |
| Phase 1B-1 thin launcher verification | `bun scripts/verification/tui/verify-thin-launcher.ts --out <abs dir>` | Checks the harness-built `agstui` (`-Wl,-dead_strip_dylibs`, `strip -x`) for signature, libraries, entitlements and size. Exercises PTY launch, peer and UID refusals, Hegel relay histories and the Rust FD 3 child across crossed frames. Reject entitled siblings before exec. Verify the shipped artifact separately. |
| Native `@wterm` journeys | `bun scripts/verification/tui/verify-native-wterm-journeys.ts --out <abs dir> [--mode all\|core\|idle\|grids]` | Signed `agstui-ui` against the signed fixture gateway: picker, approvals and questions, paging, search, prompts, queue, interrupt and exit, and one process resized through the six adopted grids |
| Stage 1, paging and daily journeys | `bun run scripts/verification/tui/verify-stage1-and-paging-wterm.ts --out <abs dir> [--only stage1\|paging\|daily\|<scenario>]` | Recorded turns, page and search bounds, cancelled reads, history changes, approval display, prompt limits, queues and repeated attaches. Exit `2` is a difference from an adopted outcome |
| Slice 3 command journeys | `bun run scripts/verification/tui/verify-slice3-commands-wterm.ts --out <abs dir> [--grid <grid>]...` | `/btw`, `/compact`, `/fork`, `/close` and `/archive` in 14 pictured states at three grids |
| Two-Mac switching | `bun run scripts/verification/tui/verify-two-mac-screen-switching.ts --out <abs dir> --far-ssh <host> --far-address <IPv4> [--smoke]` | Measures switching, opening and paging over the real link to a declared second Mac. It measures; it closes no bar |
| Signed test-drive bundle | `bun scripts/tooling/stage-signed-tui-testdrive.ts --out <abs dir>` | The four release binaries built, signed with empty entitlements and checked. Nothing is installed |
| Replay one Hegel campaign seed | `CAMPAIGN_SEED=<u64> cargo gc nextest run -p agentstudio-gateway <test>` | The gateway's Hegel campaigns run three recorded seeds and print each seed's reach receipt; this replays one |
| `gw/DEL-03`, `gw/DEL-04`, `gw/DEL-05` and `gw/DEL-08` link journeys | `bun scripts/verification/link/verify-gw-del03-link.ts --output <abs dir> [--hegel-seed <u64>] [--turmoil-seed <u64>]` | V5 codec and machines, V6 Turmoil link, V8 stock tokio-quiche sockets, V9 session switching, V13 wrong builds, V15 introduction and V16 command streams (`v16_command_streams`). Every listed link test passes, every test each adopted V15 and PQ-V3 case names passes (`introduction-required-cases.ts`), every launched binary is signed by `974QD84WVC`; `receipt.json` with head, seeds, per-journey counts and per-case lines (Verifier-run). V15 here is loopback UDP in one process with an injected directory feed, scripted Router and manual clock: not the authenticated Central feed, the real Router or two Macs |

Owning skills: [`review-agentswitchboard-tui`](.agents/skills/review-agentswitchboard-tui/SKILL.md),
[`sunstack-review-checks`](.agents/skills/sunstack-review-checks/SKILL.md),
[`verify-agentswitchboard-tui`](.agents/skills/verify-agentswitchboard-tui/SKILL.md)
and `sunstack-dev:debug-investigation`.

## Checking CI or triaging a failure

- Compare what the jobs prove with the proof the change requires; name any
  signed Apple Silicon or declared-target proof CI cannot supply.
- Load the owning skill for the failing job before diagnosing or repairing it.
- Update this file in the same change whenever a workflow job or local gate is
  added, renamed, removed or changes what it proves.
