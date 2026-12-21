# AUTOMATIONS.md

The index of automated checks in this repository: what each proves, what it
leaves to local proof, how a failure shows, and which skill owns diagnosis and
repair. Procedures live in the skills and [REVIEW.md](REVIEW.md), not here.

CI is `.github/workflows/ci.yml` (`Validate changes`) on every pull request and
every push to `main`, with two jobs: `rust` and `typescript`. CI runs on Linux:
it never runs the signed Apple Silicon builds, the compiled TUI journeys or
anything that needs the Developer ID; those need local proof through
`verify-agentswitchboard-tui`.

| Workflow and job | Trigger | Evidence and limits | Failure signal | Owning skills |
| --- | --- | --- | --- | --- |
| `ci.yml` · `rust` | Every PR and `main` push | `cargo fmt --check`; `cargo clippy -D warnings` with the 34 denied lints; `cargo nextest run --workspace` (default-build Tier 1–3 suites, production refusals, and mechanical architecture policies); the link `test-support` lane and staged gateway lane (Clippy and Nextest with `--locked`), the staged daemon lane (`cargo clippy -p agentstudio-daemon --features staged-bearer-file --all-targets -- -D warnings` and `cargo nextest run -p agentstudio-daemon --features staged-bearer-file` covering `central_machine_link_test` and the synthetic CLI end-to-end suites `cli_live_link`, `cli_central_feeds`, `cli_person_authority_*`, `cli_gateway_redial`); the cargo-modules cycle ratchet; `cargo deny check`. Linux only and unsigned: macOS-specific behaviour is not exercised. | Failing step names the file, lint, test, layer or advisory | `sunstack-review-checks`, `review-agentswitchboard-tui`, `debug-investigation` |
| `ci.yml` · `rust` · Portable core iOS compile and clippy check | Every PR and main push | Locked Cargo check and Clippy for `agentstudio-link-core` and `agentstudio-gateway-core` on `aarch64-apple-ios`. Final native linking and device execution remain separate. | Compiler or lint error | `review-agentswitchboard-tui` |
| `ci.yml` · `typescript` | Every PR and `main` push | Generated contract matches the Rust schemas and the Router read slice; `bun test` (app, client and verification-apparatus tests, vendored OpenCode excluded by `bunfig.toml`); `review/` apparatus `check`, `lint`, `format:check`, `test` with no model key. | Failing step; a contract diff names the drifted file | `review-agentswitchboard-tui`, `sunstack-review-checks` |

## Local commands

Run from the repository root. Cargo goes through `cargo gc` locally (it prunes
stale build output); on an Apple Silicon Mac every test or run executable is
signed first by `scripts/tooling/cargo_debug_signing_runner.sh`.

| Purpose | Command | Proves |
| --- | --- | --- |
| Rust format | `cargo gc fmt --all -- --check` | Formatting only |
| Rust lints | `cargo gc clippy --workspace --all-targets -- -D warnings` | The workspace lint set, tests included |
| Rust tests | `cargo gc nextest run --workspace` | Default-build Tier 1–3 behaviour, production refusals, plus the mechanical architecture policies |
| Staged daemon & CLI journeys | `cargo gc nextest run -p agentstudio-daemon --features staged-bearer-file` | Staged-only daemon authority suites (`central_machine_link_test`, `cli_live_link`, `cli_central_feeds`, `cli_person_authority_*`, `cli_gateway_redial`) |
| RAM-only identity and QUIC | `cargo gc nextest run -p agentstudio-link-quiche --features test-support --locked` | ML-DSA-65 on real loopback sockets, TLS 1.3 with X25519MLKEM768, classical-only refusal, connection cap, shutdown and the separate simulation and peer suites |
| Staged gateway | `cargo gc clippy -p agentstudio-gateway --features staged-bearer-file --all-targets --locked -- -D warnings` and `cargo gc nextest run -p agentstudio-gateway --features staged-bearer-file --locked` | Synthetic file credentials, loopback Person-Link exchanges, replay, cancellation and HTTP refusal handling |
| Rendered terminal text | `bun test apps/agentswitchboard-tui/src/session/terminal-text-sanitizer.test.ts` | 512 deterministic combinations at transcript, tool, approval, question and status boundaries, plus display width and permission checks |
| Architecture policies only | `cargo gc nextest run -p workspace-architecture-check` | File size ≤ 600, no single-word module files, crate layers, lint inheritance, `autotests = false`, dev-only test support, thin-launcher dependency-closure/LOC/forbidden-pattern ratchets |
| Portable cores | `cargo gc nextest run -p workspace-architecture-check --locked` | `portable_core_policy` checks locked iOS, Linux and macOS dependency graphs and isolated features. `di_purity_policy` checks source, test attachments, build scripts and staging gates. |
| Module-cycle ratchet | `cargo gc nextest run -p workspace-architecture-check --run-ignored only` | No new or grown module cycle (needs cargo-modules 0.28.0) |
| Bless a shrunk cycle baseline | `ARCHITECTURE_BLESS=1 cargo gc nextest run -p workspace-architecture-check --run-ignored only` | Rewrites `architecture/module-cycle-baseline.json`; refuses growth |
| Dependency policy | `cargo deny check` | Advisories, licenses, bans, sources |
| Generated contract drift | `bun run packages/agentstudio-gateway-client/scripts/generate-contract.ts --check` (`--write` to regenerate) | Client and plugin contracts match the schemas |
| TypeScript tests | `bun test` | App, client and verification-apparatus tests |
| Review checks (judged R001–R003) | `node review/src/review-checks.ts --base <rev> --head <rev>` after `pnpm --dir review install --frozen-lockfile` | Nudges only; needs `OPENROUTER_API_KEY` for judged pieces |
| Review apparatus | `pnpm --dir review run check`, `lint`, `format:check`, `test` | The runner itself, credential-free |
| Stage 1 journeys | `bun scripts/verification/tui/verify-stage1-local-gateway.ts --output <abs dir>` | Signed compiled TUI against the signed local gateway (Verifier-run) |
| Phase 1B-1 thin launcher verification | `bun scripts/verification/tui/verify-thin-launcher.ts --out <abs dir>` | Checks the harness-built `agstui` (`-Wl,-dead_strip_dylibs`, `strip -x`) for signature, libraries, entitlements and size. Exercises PTY launch, peer and UID refusals, Hegel relay histories and the real Bun FD 3 client. Verify the shipped artifact separately. |
| gw/DEL-07 V7 paging and V14 search journeys | the same command with `--mode v7`, `--mode v14` or `--mode all` (Stage 1 + V7 + V14) | Signed compiled TUI paging and searching through the signed local gateway, with its counters (Verifier-run) |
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
