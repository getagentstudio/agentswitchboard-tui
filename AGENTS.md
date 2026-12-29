# AGENTS.md

The native Rust AgentSwitchboard TUI in `ui-rs/` uses the public interfaces
of the vendored OpenCode `cli-rs`. The root Rust workspace under `crates/`
owns the gateway, launcher, daemon, projection and driving core.

- [REVIEW.md](REVIEW.md) — review criteria; read by the Reviewer before judging a change and the Builder before opening a pull request.
- [VERIFICATION.md](VERIFICATION.md) — verification routes; read by the Verifier before observing a change and the Builder before handing one over.
- [RELEASE.md](RELEASE.md) — release steps; read by the Initiative Lead, or whoever releases, before staging, a deploy or a release.
- [AUTOMATIONS.md](AUTOMATIONS.md) — index of automated commands; read by whoever reads a red check or edits CI.

## Standards

Whose standards: the owner's (sunstack-dev). Load these before the work they
govern; where this file is stricter, this file wins.

- `sunstack-dev:domain-code-standards` and `sunstack-dev:domain-rust` (Rust),
  `sunstack-dev:domain-typescript` (TypeScript).
- `sunstack-dev:principle-types-are-communication` for every state, id or
  shape that crosses a boundary.
- `sunstack-dev:practices-testing` for what tests a change needs, and
  `sunstack-dev:practices-verification` for proof on a declared target.
- `sunstack-dev:hegel` and `sunstack-dev:hegel-review` for property tests.

The rules those standards set here:

- **Names.** A module file is named for its responsibility in 2–3 words
  (`session_source.rs`, `gateway-client.ts`). No single-word module files;
  only toolchain entry points keep one word (`lib.rs`, `main.rs`, `mod.rs`,
  `error.rs`, `build.rs`, `main.ts`, `index.ts`). Test files take their
  subject's name plus `_test` / `.test`.
- **File size.** A hand-written Rust or TypeScript file stays at or under 600
  physical lines. Split by responsibility before the cap, not at it. Generated
  files say so on their first line (`// Generated ...` or `// @generated`) and
  are regenerated, never hand-edited.
- **Lints.** Crates inherit `[lints] workspace = true`, including
  `unsafe_code = "forbid"` and all 34 denied Clippy lints. The sole exception
  is `crates/local-peer-auth` under TUI-D4 Option A (Owner Review ID
  `46630b90-db75-445c-a6ee-bc3c44c6c6d9`). Its audited C boundary for macOS
  `LOCAL_PEERTOKEN` and `SecCode` uses `unsafe_code = "deny"` with a local
  `#[expect(unsafe_code, reason = "...")]` for each necessary FFI operation.
  `manifest_standards.rs` requires every other Rust and Clippy lint to match
  the workspace. Never use `#[allow]`.
  `clippy.toml` relaxes `unwrap`/`expect`/`panic`/indexing in `#[test]` code
  and `cfg(test)` modules only.
- **Rust test layout.** See [Rust Test Layout](#rust-test-layout).
- **Property tests are the norm.** Tier 2 state-machine and property tests use
  Hegel (`hegel.workspace = true`, the `hegeltest = "=0.54.3"` pin with the
  `static-engine` feature). A campaign that claims to reach branches records
  them with `agentstudio_test_support::ReachTracker` and ends with
  `assert_all_reached()`; a standalone example test never substitutes for
  campaign reachability. Every property suite is checked against the 12
  `hegel-review` checks (H1–H12). Tier 3 network, link and reconnect
  simulations use Turmoil (`turmoil.workspace = true`, `=0.7.2`).
- **Architecture.** Crate layers point down
  (`agentstudio-gateway-contract` → `agentstudio-gateway` and
  `agentstudio-daemon`, and `agentstudio-link-wire` →
  `agentstudio-link-core` → `agentstudio-link-quiche`); every new crate
  declares its layer in
  `crates/workspace-architecture-check/tests/integration/crate_layers.rs`.
  Module cycles never grow: see [Module Cycle Ratchet](#module-cycle-ratchet).
- **Build hygiene.** On local macOS machines with `mise` and `mbx`, prepend
  `$HOME/.local/share/mise/shims` to `PATH` and run Cargo through `mbx`
  (`mbx build`, `mbx check`, `mbx clippy`, `mbx nextest run`) to use the
  shared APFS copy-on-write cache. Plain `cargo` bypasses `mbx` unless a shim
  routes it there. Without `mbx`, use `cargo gc` (`cargo gc clippy`,
  `cargo gc nextest run`). Never execute a freshly built binary unsigned:
  see [Signed Debug Builds](#signed-debug-builds).
- **Vendored OpenCode is read-only.** `vendors/opencode` is a submodule pinned
  to an upstream commit. Never edit, patch or fork it; build on its public
  interfaces. A bump of the pin is its own reviewed change.

The mechanical parts of these rules (file size, single-word names, crate
layers, lint inheritance, `autotests = false`, test-support edges, module
cycles) are tests in `crates/workspace-architecture-check`, run by
`cargo gc nextest run --workspace`.

## Thin Launcher And Local Peer Auth

`crates/agstui-launcher` and `crates/local-peer-auth` must remain a strict
thin loader. Preserve the exact production dependency closures enforced by
[`thin_launcher_policy.rs`](crates/workspace-architecture-check/tests/integration/thin_launcher_policy.rs).
Require hardened runtime and empty entitlements for both
`agstui` and its pinned native sibling `agstui-ui`. Reject an entitled
sibling before exec. Keep unsafe code confined to audited OS operations in `local-peer-auth` for
peer verification and FD 3 handoff and adoption. Keep business logic, async
work, UI, HTTP and protocol handling out of both crates.

Structure governs thinness. Line caps are engineering sanity checks only.
They grant no feature budget and never trigger owner escalation. Preserve
every security check when adjusting the code or the caps.

## Languages

- No Python in this repository. Write code in TypeScript (run with Bun) or
  Rust; for any other language, ask the owner first.

## Rust Test Layout

- Colocate unit tests with their implementation in sibling `*_test.rs` files,
  attached with `#[cfg(test)] #[path = "<name>_test.rs"] mod tests;`.
- Set `autotests = false`. Declare one nonempty integration target at
  `tests/integration/main.rs` and one nonempty e2e target at
  `tests/e2e/main.rs` when that kind of test exists. No loose `tests/*.rs`
  targets and no empty aggregates.
- Keep `tests/README.md` describing what each test folder covers.
- Run tests under nextest, with one process per test.

## Test Ownership And Proof

1. **Where a test goes.** A private implementation detail goes in the sibling
   `*_test.rs`. A crate's public API goes in its `tests/integration`. A
   whole-process journey goes in `tests/e2e`.
2. **Shared test code.** Used by one package: it lives in that package's
   tests. Used by two or more: it lives in a named support crate
   (`*-test-support`, `publish = false`), such as `agentstudio-test-support`.
   Never `#[path]` into another crate.
3. **Production never sees test support.** A support crate appears only in
   `[dev-dependencies]` (checked by `test_support_policy.rs`). A test never
   widens a production API.
4. **Proof never changes in a move:** ignores, scheduling, deadlines,
   per-case process isolation and zero-match checks stay as they are.

## Time

No wall-clock testing. Time comes from one injected clock, created in one
place and passed down; new production code and tests never read or sleep on
the system clock or Tokio's time directly, and tests advance only that clock.
Review rules R001–R003 in [REVIEW.md](REVIEW.md#time) flag the most visible
breaks. Existing gateway code that predates this rule is debt to retire when
its module is next changed, not a pattern to copy.

## Dependency injection and cross-platform portability (D175)

Keep the `agentstudio-gateway` core and `agentstudio-link-*` protocols portable
across iOS (embedded in the OpenCode app), Linux and macOS. Keep `agstui`
usable in any terminal. Each platform's composition root supplies identity
storage, TLS trust, transport and IPC, peer authentication, launch, clocks,
environment, paths, signals and entropy through explicit ports. Keep Unix
servers (`unix_http`), desktop brokers, `local-peer-auth`, `agstui-launcher`,
macOS APIs (SecCode, LOCAL_PEERTOKEN and POSIX_SPAWN_START_SUSPENDED)
and direct `std::fs` key reads out of the core. Never weaken a security check
to satisfy a size cap. Split the code or raise the conflict with the owner.
Enforce explicit security policy even when a dependency or port is unavailable; fail closed rather than falling back.

## Post-quantum cryptography (D130)

Use ML-DSA-65 (32-byte FIPS 204 seeds and explicit `alg` and `kid` headers),
ML-KEM-768 in hybrid TLS 1.3 (`X25519MLKEM768`), AES-256-GCM and SHA-512,
HKDF-SHA512 and HMAC-SHA512 on Switchboard-controlled surfaces. Reject new
Ed25519/EdDSA, ECDSA (P-256/P-384), RSA, SHA-256 signing or integrity digests,
and `ring`. Limit exceptions to documented OS or external protocol
requirements. A macOS SecCode CDHash never dictates how we sign a manifest.

## Reviews

Before judging any diff, every reviewer (Claude, OpenAI, Gemini or human) must load
`AGENTS.md`, [REVIEW.md](REVIEW.md) and the entire
[review-agentswitchboard-tui](.agents/skills/review-agentswitchboard-tui/SKILL.md) skill, including its references,
from the destination commit before the change's own commits (`<merge-base>`).
Follow “Where the rules are read from” in that copy of `REVIEW.md`.

## Module Cycle Ratchet

With cargo-modules 0.28.0 installed, run
`cargo gc nextest run -p workspace-architecture-check --run-ignored only`.
After reducing cycles or their edges, update
`architecture/module-cycle-baseline.json` with
`ARCHITECTURE_BLESS=1 cargo gc nextest run -p workspace-architecture-check --run-ignored only`;
blessing an existing baseline refuses growth. The baseline is currently all
empty: every crate is cycle-free, so any cycle fails.
[architecture/README.md](architecture/README.md) explains the scan and its
negative-control fixture.

## Signed Debug Builds

Local Apple Silicon `cargo run`, `cargo test` and `cargo nextest run` go
through `scripts/tooling/cargo_debug_signing_runner.sh` (set in
`.cargo/config.toml`), which signs every executable it runs with the Developer
ID of team `974QD84WVC` before launch: `agentstudio-gateway` and
`agentstudio-daemon` as `dev.shravansunder.<binary>.debug`, test and
example binaries as `dev.shravansunder.test.<name>`. macOS verifies each new
ad-hoc-signed executable it launches, and nextest launches every test binary.
A binary another process starts directly bypasses the runner; sign it first
with `scripts/tooling/cargo_debug_signing_runner.sh --sign-only <executable>...`.
The thin launcher and signed picker chain drivers sign their own artifacts. When signing cannot happen the runner refuses to run the executable.

## Cargo Build Storage

- On local macOS machines with `mise` and `mbx`, run
  `export PATH="$HOME/.local/share/mise/shims:$PATH"` and use `mbx build`,
  `mbx check`, `mbx clippy` or `mbx nextest run`. The shared APFS copy-on-write
  cache lets worktrees reuse build artifacts without duplicating all of
  `target/`. A `mise` shim for `cargo` alone does not route builds through `mbx`.
- Without `mbx`, prefer `cargo gc` over `cargo clean`. It collects stale build
  artifacts after each command.
- During development, default to `mbx check -p <package>` and the narrowest
  relevant `mbx nextest run -p <package> <test>`. Without `mbx`, use
  `cargo gc check -p <package>` and `cargo gc nextest run -p <package> <test>`.
  Reserve workspace-wide runs for completion and preserve every required gate.

## Upstream Workarounds

- Fork an upstream dependency, or pin a fork of one, only with the owner's
  explicit approval. Prefer public interfaces; propose upstream changes
  upstream.
