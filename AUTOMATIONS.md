# AUTOMATIONS.md

The index of automated checks in this repository: what each proves, what it
leaves to local proof, how a failure shows, and which skill owns diagnosis and
repair. Procedures live in the skills and [REVIEW.md](REVIEW.md), not here.

The `Validate changes` workflow selects a plan for every pull request,
`merge_group` (`checks_requested`) and push to `main`. The selected jobs run
in parallel on Linux. `CI Gate` checks the plan and all four job results, including skips.

- `docs` skips all four for ordinary root Markdown and documentation assets
  under `docs/`. Policy files run review checks. Legal files always get full CI.
- `ts_only` runs `typescript` for skill guidance, skill links and the root
  policy files `AGENTS.md`, `REVIEW.md`, `VERIFICATION.md` and `AUTOMATIONS.md`,
  alone or with ordinary docs.
- `ui_only` runs `typescript` and `rust-ui` for `ui-rs/` changes, optionally
  with guidance and docs. The UI job also runs the root architecture and cycle
  checks in this mode.
- `full` runs all four for every merge group, pushes by default, empty or
  unreadable diffs, and any other path, including review code, tooling, shared Rust sources and vendor pins.
- `cache_warm` is restricted to pushes to `main`. Set the repository variable
  `CI_MERGE_QUEUE_ACTIVE=true` only after the merge queue is active. Unset it
  to restore full checks on push. The three Rust jobs retain compilation and
  Clippy, build test targets with `mbx nextest run --no-run` and skip test
  execution, cycle, dependency and release license checks. TypeScript skips.
  CI Gate rejects any reduced plan for a merge group.

## Flake quarantine

Only a 🦁 Lead may approve an entry in [flake-quarantine.json](scripts/tooling/flake-quarantine.json).
Record a unique ID, workspace (`root` or `ui-rs`), crate, exact test name,
reason, approving 🦁 Lead and UTC timestamps. Every entry needs a GitHub or
Linear tracking ticket (`issueUrl`) and a suspected root cause (`cause`, 10–300
trimmed characters). If the cause is unknown, write `cause unknown, being looked at`.
The addition time cannot be in the future. Expiry must follow it by at most
14 days. Every non-docs plan rejects malformed, duplicate, future-dated or
expired entries. Remove or fix them before retrying.

The [validator](scripts/tooling/validate-flake-quarantine.ts) permits quarantine
only for these workspace and crate pairs.

| Workspace | Eligible crates |
| --- | --- |
| `root` | `agstui-projection`, `agstui-driving-core` |
| `ui-rs` | `agstui-native-ui`, `agstui-opencode-transport` |

A workspace mismatch fails validation. All other crates stay protected by
default, including newly added crates, `local-peer-auth`, `agstui-launcher`
and the daemon, broker, gateway, link, plugin, test support and architecture crates.

Even in eligible crates, core safety and invariant tests must stay blocking.
The validator matches whole test name segments regardless of case, including
listed inflections such as `cancels`, `authenticated`, `receipts` and `persisted`.
Protected terms cover lost messages and delivery, stop and interrupt handling,
approvals, sign-in and authentication, security and key custody, store upgrades,
migrations and recovery. Use the in-binary test path without the crate prefix.

Each workspace excludes only validated crate and test pairs from its blocking
suite and runs them separately with visible warnings. Feature-specific runs remain
blocking. [CODEOWNERS](.github/CODEOWNERS) requests @ShravanSunder for
workflows, actions, ownership, tooling and release, review and automation docs.
Required approval depends on repository settings.

## Workflow jobs

All jobs default to `ubuntu-latest`. For same-repository PRs, merge groups and pushes,
`TUI_RUST_RUNNER` overrides only `rust-tests` and `TUI_RUST_CHECKS_RUNNER`
overrides only `rust-checks`. External fork PRs always use `ubuntu-latest`.

The `ci-${{ github.ref }}` concurrency group uses
`cancel-in-progress: ${{ github.ref != 'refs/heads/main' }}`. New PR runs
cancel older runs for the same PR. A push to `main` lets the running workflow
finish saving its caches.

CI sets `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`.
`MBX_RESTORE_HARDLINK=0` and `MBX_STORE_HARDLINK=0` disable hardlinks on
restore and save. Each Rust job uses its own cache through `mbx` with
`cache-generation: v2`, `incremental: "false"` and `compiler-warm: "false"`.
Only successful Rust jobs on pushes to `main` can save Rust caches. The
gateway variants live in `$RUNNER_TEMP` outside the cached build tree.

On pushes to `main`, once the plan and all three Rust jobs succeed,
`prune-caches` deletes superseded caches on `refs/heads/main` and checks the
10 GB repository budget across all refs in GitHub's Actions cache store.
PR caches count toward the budget and remain untouched. The job neither
prunes nor counts caches stored outside GitHub by third-party runners,
such as a Blacksmith runner selected through `TUI_RUST_RUNNER`.
CI Gate does not wait for pruning.

Signed Apple Silicon journeys still require local proof through
`verify-agentswitchboard-tui`. The separate macOS release workflow runs
only by manual dispatch in the `production` environment, without shared caches.

| Workflow and job | Trigger | Evidence and limits | Failure signal | Owning skills |
| --- | --- | --- | --- | --- |
| `ci.yml` · `plan` | Every PR, merge group and `main` push | Selects jobs from the PR merge-base diff, including both sides of renames. | Missing or invalid outputs fail the gate | `debug-investigation` |
| `ci.yml` · `rust-checks` | `full` and `cache_warm` | Both modes run formatting, workspace Clippy with 34 denied lints and feature checks for `test-support`, `staged-bearer-file` and `fixture-broker`. `full` runs the module-cycle ratchet and `cargo deny check`. `cache_warm` compiles the architecture tests without running them. Locked Cargo check and Clippy cover `agentstudio-link-core`, `agentstudio-gateway-core`, `agstui-projection` and `agstui-driving-core` on `aarch64-apple-ios`. Native linking and device execution remain separate. | Failing step names the file, lint, cycle or advisory | `sunstack-review-checks`, `review-agentswitchboard-tui`, `debug-investigation` |
| `ci.yml` · `rust-tests` | `full` and `cache_warm` | Builds default, staged and fixture gateways. In full mode runs locked Nextest suites for the workspace (Tier 1–3 and architecture policies, including portable cores), default gateway peer refusal, link simulations, staged daemon and gateway journeys, broker fixtures and release-profile isolation. Installs `aarch64-apple-ios` for portable-core checks. | Failing build, test, policy or required test filter | `sunstack-review-checks`, `review-agentswitchboard-tui`, `debug-investigation` |
| `ci.yml` · `typescript` | All except `docs` and `cache_warm` | Frozen root Bun install, quarantine validation, folder file counts, `bun test` for verification and tooling, and credential-free review checks with pnpm. PRs and merge groups also check the baseline against the event's base commit. | Failed step names the suite or offending folder | `review-agentswitchboard-tui`, `sunstack-review-checks` |
| `ci.yml` · `rust-ui` | `ui_only`, `full` and `cache_warm` | All modes stage OpenTUI, format, check `agstui-switchboard-plugin` independently of workspace features and run Clippy. `cache_warm` compiles UI tests without running them. `ui_only` and `full` run the tests, verify release licenses and the tree-sitter-hcl pin, and run cargo deny. `ui_only` also runs root architecture and cycle checks. | Failed build, test, pin or dependency check | `review-agentswitchboard-tui` |
| `ci.yml` · `ci-gate` | Always | Requires a successful plan, consistent flags and success for every selected job. Others may succeed or skip. | Invalid plan, required skip, failure or cancellation | `debug-investigation` |
| `ci.yml` · `prune-caches` | Push to `main` after Rust cache writers succeed | Logs the plan before deleting superseded main caches by ID, then checks usage across all refs. Both operations cover only GitHub's Actions cache store. | Invalid inventory, ambiguous saves, GitHub CLI failure or usage above 10 GB | `debug-investigation` |
| `release.yml` · `release` | Manual dispatch on a version tag, or on `main` with a tag input | Checks the exact tag and, for an input, ancestry on `main`. Builds, signs and verifies the macOS archive. | Failed validation, signing or archive step | `verify-agentswitchboard-tui` |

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
| Folder file count | `bun run scripts/tooling/check-folder-limits.ts` | Counts direct `.rs`, `.ts` and `.tsx` files. Each `src` root allows 8, its subfolders and all `tests` folders allow 16. Colocated unit tests outside `tests` are excluded. Unchanged exceptions warn. Add `--base-ref origin/main` to reject new or raised allowances and baseline deletion. |
| Bless shrunk folder baseline | `bun run scripts/tooling/check-folder-limits.ts --bless` | After a folder shrinks, record the lower count or remove the exception in `architecture/folder-file-count-baseline.json`. Commit the update with the change. An existing baseline refuses growth and new exceptions. |
| Module-cycle ratchet | `cargo gc nextest run -p workspace-architecture-check --run-ignored only` | No new or grown module cycle (needs cargo-modules 0.28.0) |
| Bless a shrunk cycle baseline | `ARCHITECTURE_BLESS=1 cargo gc nextest run -p workspace-architecture-check --run-ignored only` | Rewrites `architecture/module-cycle-baseline.json`; refuses growth |
| Dependency policy | `cargo deny check` | Advisories, licenses, bans, sources |
| Workflow lint | `actionlint .github/workflows/ci.yml` and separately `actionlint .github/workflows/release.yml` | CI must exit 0. Compare release diagnostics with the merge base and require zero new findings. |
| Quarantine validation | `bun run scripts/tooling/validate-flake-quarantine.ts` | Checks schema, uniqueness and expiry. Use `--print-filter root` or `--print-include-filter ui-rs` to inspect Nextest filters. |
| Workflow tests | `bun test scripts/tooling/select-ci-plan.test.ts scripts/tooling/ci-workflow.test.ts scripts/tooling/validate-flake-quarantine.test.ts scripts/tooling/prune-main-caches.test.ts` | Path classification, job routing, gate outcomes, cache pruning and budget, dispatch guards and release tag propagation |
| Preview cache pruning | `bun run scripts/tooling/prune-main-caches.ts --plan <utc-timestamp>` | Reads cache inventory JSON from stdin and prints the plan using the first writer's start time. Makes no GitHub calls. |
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
