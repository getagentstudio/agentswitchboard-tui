# Reviewing an agentswitchboard-tui change

This file is for any agent or person reviewing a change to this repository. It
says how to review one, routes changed paths to lenses and proof gates, and
states the review rules. The automated rules below are also the rulebook for the
checks in [`review/`](review/README.md): each automated rule statement carries a
hidden marker that binds it to its check.

It adds repository review criteria to [AGENTS.md](AGENTS.md); it does not
replace it. Per-area checklists live in
[`.agents/skills/review-agentswitchboard-tui/SKILL.md`](.agents/skills/review-agentswitchboard-tui/SKILL.md).
The commissioned review procedure (for agents, `role-reviewer`) retains check
selection, reviewer independence, and the final report. Running the automated
nudges and the mechanical source-file gate belongs to
[`sunstack-review-checks`](.agents/skills/sunstack-review-checks/SKILL.md);
driving declared-target journeys belongs to
[`verify-agentswitchboard-tui`](.agents/skills/verify-agentswitchboard-tui/SKILL.md).
Report any conflict between sources instead of settling it quietly.

## What review is here

Review checks a change's quality, its fit with the design it claims to follow,
and the repository's rules. Verification, which proves behaviour on the real
target, is a different role and is not covered here.

## Where the rules are read from

The rules are read from the destination branch at the commit before the change's own commits, never from the change, and the review names the source it read.

[AGENTS.md](AGENTS.md#reviews) adopts this rubric. Every reviewer (Claude,
OpenAI, Gemini or human) must load the following at that commit before judging
a diff. The commissioned procedure (`practices-review`) resolves the commit,
called `<merge-base>` here. Use `git show <merge-base>:<path>`, never candidate
worktree links.

- `AGENTS.md`, `REVIEW.md`, `VERIFICATION.md`, `.agents/skills/review-agentswitchboard-tui/SKILL.md`
  and `.agents/skills/review-agentswitchboard-tui/references/*.md`
- `.agents/skills/sunstack-review-checks/**`, `review/sunstack.lint.json` and
  `review/rules/review.rules.json`

- **Proposed policy:** when `<target>` edits `AGENTS.md`, `REVIEW.md`,
  `VERIFICATION.md`, `review/**`, `.agents/skills/**`, or
  `crates/workspace-architecture-check/**`, review those edits separately as
  proposed policy against the trusted base rubric and the governing spec or
  commission.
- **Combined policy + Rust edits:** `node review/src/review-checks.ts` loads
  `REVIEW.md` and the `review/` rulebook from the checked-out tree. Whenever
  `<target>` modifies `REVIEW.md`, `review/**` or
  `.agents/skills/sunstack-review-checks/**` alongside Rust files under
  `crates/`, **never execute candidate-owned `review/**` tooling with reviewer
  credentials (`OPENROUTER_API_KEY`)**. Satisfy R001–R003 by either running the
  trusted `<merge-base>` runner, or a full manual audit of every changed Rust
  file against `<merge-base>`'s R001–R003 (a manual audit receipt plus an
  explicit candidate `review-checks.ts` command N/A). Validate the proposed
  `review/**` only with credential-free apparatus checks
  (`env -u OPENROUTER_API_KEY pnpm --dir review ...`).
- **First introduction:** when no rubric exists at `<merge-base>` (this file's
  first PR), evaluate the proposed rubric as the subject under the governing
  commission and the owner's sunstack-dev standards named in `AGENTS.md`.

## How to review a change

1. List changed paths with `git diff --no-renames --name-only <merge-base>..<target>`
   using the commissioned revisions. Never substitute ambient `HEAD`.
2. Match every changed path to **all matching rows** in the routing table below
   (union across rows; the fallback row for anything else), and apply each
   row's gates to the files and claims they affect.
3. Read the change on `<target>` and the design it claims to follow. Open cited
   source on `<target>` before claiming a finding.
4. Run the checks ([Running the checks](#running-the-checks)) unless the
   combined-policy branch above applies; decide every nudge at its line.
5. Report each finding with its repository-relative `path:line`, its rule and
   source, the wrong behaviour or exposure that results, and its severity
   (`Blocking` or `Non-blocking`). A missing proof gate is a finding, not a pass.
   Report triggered watch-item observations separately under
   `Advisory (watch: <ID>)` (see [Watch items](#watch-items-non-blocking-until-adopted) below).

Check output names absolute paths on the machine that ran it. Don't paste it
into a public pull request, issue or thread; quote repository-relative paths.

Apply [DI and cross-platform checks](.agents/skills/review-agentswitchboard-tui/references/di-and-cross-platform.md)
to platform and cryptographic boundaries. Use [verification and hygiene](.agents/skills/review-agentswitchboard-tui/references/verification-and-hygiene.md)
to judge coverage and publication evidence.

## Routing: changed path → lenses → proof gates

Every Rust change under `crates/` also requires `cargo gc fmt --all -- --check`,
`cargo gc clippy --workspace --all-targets -- -D warnings`,
`cargo gc nextest run --workspace` (which includes the source-file, layer,
manifest and test-support architecture tests), and the automated review checks.
Every TypeScript change also requires `bun test`.

| Changed paths | Lenses | Proof gates |
| --- | --- | --- |
| `crates/agstui-launcher/**`, `crates/local-peer-auth/**` | High scrutiny for peer identity, hardened runtime and empty entitlements `{}` for launcher and UI, inherited FD 3, stream release and launcher size. Check [Linux DEL-06, `POSIX_SPAWN_START_SUSPENDED`, `CLOEXEC` and terminal environment](.agents/skills/review-agentswitchboard-tui/references/di-and-cross-platform.md#2-runtime-ports) without weakening guards for size. Cap `agstui-launcher` at 442 non-test LOC across three files and `local-peer-auth` at 450 across two | Run `thin_launcher_policy` and `manifest_standards` in `workspace-architecture-check`, the relay Hegel campaign, `rust_fd3_client_survives_crossed_frames_then_rejects_future_id`, and `verify-thin-launcher.ts`. Require `initiative/D171` As-Built Trio Frontier Security Counsel before production cutover. |
| `crates/agentstudio-gateway-contract/**` (incl. `crates/agentstudio-gateway-contract/contract/**`, `crates/agentstudio-gateway-contract/examples/export_contract.rs`) | Keep the crate a leaf with no I/O, runtime or Tokio. Require closed wire shapes (`deny_unknown_fields`, closed kinds) and exact `u64` positions. Preserve `contract/router-read-contract/recorded-turns.json`. | Run crate and consumer Rust tests, including native transport and plugin tests, plus 🔬 Verifier journeys when wire behaviour changes. **Open gap** — no automated drift check compares `contract/**` JSON schemas with `examples/export_contract.rs` output. |
| `crates/agentstudio-gateway/**` | Unix HTTP gateway and fixture source: observation order and terminal rules, cancellation retires the source, bounded frames; Time rules R001–R003. Check the contract leaf and allowed edges in `crate_layers.rs`. Isolate platform adapters from portable logic per [DI checks](.agents/skills/review-agentswitchboard-tui/references/di-and-cross-platform.md) | Run crate unit and Hegel suites. Use `verify-p2-1-launcher-gateway-chain.ts` for the launcher and picker chain. Compiled native end-to-end coverage of served behaviour (framing, reconnect and scripted faults) remains an open gap tracked in `verify-agentswitchboard-tui` as `draft (native driver pending)`. |
| `crates/agentstudio-link-wire/**`, `crates/agentstudio-link-core/**` | Keep codecs and state machines free of I/O, OS calls, clocks and RNG | Crate tests and affected iOS, Linux and macOS builds and runtime evidence |
| `crates/agentstudio-link-quiche/**` | Inject clock, identity, UDP and TLS. Require ML-DSA-65 and `X25519MLKEM768`, no production PEM reads or 0-RTT tickets | Handshake and early-data refusal tests, pin expiry at admission and reply release |
| `crates/agentstudio-router-broker/**` | Separate wire and peer authentication. Require D130 manifest signing and flag Ed25519/SHA-256 regressions | Broker and peer refusal tests with isolated `router_root` |
| `crates/agentstudio-daemon/**` | Check admission, loopback versus authenticated remote routes, ephemeral ML-DSA-65 handle and one injected clock | Daemon admission tests and release refusals without staging flags |
| `crates/agentstudio-test-support/**`, `**/*_test.rs`, `crates/*/tests/**` | Test layout and ownership (`AGENTS.md`); Hegel campaign reachability via `ReachTracker`; H1–H12; red/restore for changed guards | Affected suites; observed red for each changed guard |
| `crates/workspace-architecture-check/**`, `architecture/**` | Proposed policy; ratchet may only shrink; layer table complete; source-file thresholds and entry-point list unchanged without owner decision | `cargo gc nextest run -p workspace-architecture-check` plus `--run-ignored only` and the planted-cycle negative control |
| `ui-rs/**` | Public OpenCode interfaces, `unsafe_code = "forbid"`, no direct `ring`, no `ts` or `script` features on `opencode-tui` or `opencode-plugin`. Check FD 3, projection, paging and visual interaction. | With OpenTUI staged, run `cargo fmt --manifest-path ui-rs/Cargo.toml --all -- --check`, `cargo check --manifest-path ui-rs/Cargo.toml -p agstui-switchboard-plugin --locked`, `cargo clippy --manifest-path ui-rs/Cargo.toml --workspace --all-targets --locked -- -D warnings`, `cargo nextest run --manifest-path ui-rs/Cargo.toml --workspace --locked`, `cargo deny --manifest-path ui-rs/Cargo.toml check`, `bun run scripts/tooling/verify-release-licenses.ts --mode ci` and affected native journeys. |
| `scripts/verification/tui/**` | Verifier-owned apparatus: drivers observe, never fix product; signed binaries; declared targets | `bun test` (apparatus tests); apparatus checks are not product proof |
| `review/**`, `REVIEW.md`, `VERIFICATION.md`, `RELEASE.md`, `.agents/skills/**`, `.claude/skills/**`, `AGENTS.md`, `AUTOMATIONS.md` | Proposed policy (see top); marker and rulebook integrity; symlinks relative and in-repo | `pnpm --dir review run check`, `lint`, `format:check`, `test` |
| `Cargo.toml`, `Cargo.lock`, `clippy.toml`, `rustfmt.toml`, `deny.toml`, `.cargo/**`, `bunfig.toml`, `package.json` | Workspace lints (34 denied + `unsafe_code = "forbid"`); pins (`hegeltest =0.54.3`, `turmoil =0.7.2`); no unapproved forks; test-support dev-only | `cargo deny check`; affected build/test gates |
| `scripts/tooling/**` | Signing runner fails closed; identifiers stable | Manual review; a signed `cargo gc nextest run` |
| `.gitmodules`, `vendors/opencode` | Pin bumps only, as their own reviewed change; never a patch | Full `ui-rs` gates and signed picker chain on the new pin |
| Any other path (fallback) | No Python, no secrets or local paths in diff, commits or PR text | Affected checks plus manual review |

## Core blocking invariants

- **Portability (D175).** Require the gateway core to build and run on iOS,
  Linux and macOS and the TUI to work in any terminal. Platform roots inject
  key custody, TLS trust, IPC, transport, peer auth, launch, time, environment,
  filesystem paths, signals and entropy through ports.
  See [AGENTS.md § Dependency injection and cross-platform portability](AGENTS.md#dependency-injection-and-cross-platform-portability-d175).
- **Cryptography (D130).** Use ML-DSA-65 (32-byte FIPS 204 seeds and explicit `alg` and `kid`
  headers), ML-KEM-768 in hybrid TLS 1.3 (`X25519MLKEM768`), AES-256-GCM
  and SHA-512, HKDF-SHA512 and HMAC-SHA512 on Switchboard-controlled
  surfaces. Reject new Ed25519/EdDSA, ECDSA (P-256/P-384), RSA, SHA-256
  signing or integrity digests, and `ring`. Limit exceptions to documented
  OS or external protocol requirements. A macOS SecCode CDHash never
  dictates how we sign a manifest.
  See [AGENTS.md § Post-quantum cryptography](AGENTS.md#post-quantum-cryptography-d130).
- **Enforcement.** Apply explicit policy even when a dependency is missing.
  Preserve every security check under size limits and require evidence that
  release and feature-gated refusal tests compiled and ran. See
  [AGENTS.md § Dependency injection and cross-platform portability (D175)](AGENTS.md#dependency-injection-and-cross-platform-portability-d175)
  and [D130 signing and refusal checks, §§4–5](.agents/skills/review-agentswitchboard-tui/references/di-and-cross-platform.md#4-post-quantum-cryptography-d130).
- **Time (R001–R003).** Tests never wait on real time; production code never
  makes its own clock source or times its own state from the system clock.
- **Architecture ratchet.** Module cycles never grow
  (`architecture/module-cycle-baseline.json`); crate layers point down; named
  `*-test-support` crates appear only in `[dev-dependencies]`.
- **Source files.** Hand-written Rust/TypeScript files stay at or under 600
  physical lines; no single-word module files outside the toolchain entry
  points. `GRANDFATHERED_SINGLE_WORD_PATHS` is empty (`&[]`).
- **Lints.** Require workspace inheritance everywhere except `local-peer-auth`
  (TUI-D4 Option A, Owner Review ID `46630b90-db75-445c-a6ee-bc3c44c6c6d9`).
  At that audited C boundary for macOS `LOCAL_PEERTOKEN` and `SecCode`, require
  `unsafe_code = "deny"` and a reasoned `#[expect(unsafe_code, reason = "...")]`
  per unsafe operation. Check all other Rust and Clippy lints against the
  workspace with `manifest_standards.rs`. Reject `#[allow]` in every crate.
- **Vendored OpenCode.** Untouched except as a reviewed pin bump.
- **Signing.** Debug executables run signed (`scripts/tooling/cargo_debug_signing_runner.sh`).
- **Hygiene.** Zero secrets, credential URIs, account IDs, private machine
  names or local user paths across added diff lines, commit messages and PR
  description.

## What the author's proof report must contain

- The tested commit, exact commands, exit codes, and pass/fail/skip counts.
- The automated review checks' exit code and summary line, with a decision for
  every nudge or unevaluated piece (or the combined-policy receipt).
- Every applicable tier of the pyramid in the review skill accounted for:
  observed proof or a justified N/A (see [PROOF-GAP-01](#proof-gap-01--missing-required-proof-blocks)).
- For Hegel campaigns: configured case counts and `ReachTracker` receipts
  showing generated histories reach the claimed branches.
- For each added or modified high-risk guard: an observed behavioural red at
  the expected assertion and a green restore.

## Not findings (intentional patterns)

- `allow-expect-in-tests`, `allow-unwrap-in-tests`, `allow-panic-in-tests` and
  `allow-indexing-slicing-in-tests` in `clippy.toml` (tests only).
- A crate-level `#![expect(clippy::unwrap_used, ...)]` (and `clippy::panic`) on
  an integration target's `main.rs`, with a reason, because its shared helpers
  are not `#[test]` functions.
- Single-word `main.ts`/`build.rs`/`mod.rs`-style entry points listed in `source_file_policy.rs`.
- `// Generated ...` files over 600 lines.

## Severity

**Blocking.** The merge waits until fixed or an explicit owner decision is cited.

- Breaks a core invariant above, R001–R003 (confirmed after reading the code),
  `AGENTS.md`, or a public wire contract.
- A claimed test or property cannot fail for the wrong behaviour, relies only
  on standalone witnesses for campaign reachability, or weakens an assertion.
- Leaks a secret, private identifier, machine name or local path.
- A required proof gate is missing, or a command/exit/count is unreported ([PROOF-GAP-01](#proof-gap-01--missing-required-proof-blocks)).
- Answers with something invented where the backend cannot answer instead of refusing as unsupported or showing as unknown ([NO-INVENTED-ANSWER-01](#no-invented-answer-01--no-invented-answers-when-the-backend-cannot-answer)).

**Non-blocking.** Record it; it can be fixed later: naming or readability
improvements that leave behaviour unchanged, extra coverage beyond the claim,
documentation drift outside the changed surface.

"I would write it differently" is not a finding. Every finding names its source
anchor and its consequence.

## The rules

### Time

Code takes time from one injected clock, created once and passed down. New
code takes every clock read, sleep and timeout from that clock; that is the
Time rule in [AGENTS.md](AGENTS.md#time). These checks flag only the subset a
reviewer most needs to see: tests that need real time to pass, and production
code that makes its own clock or times its own state from the system clock. An
example marked "Not flagged by this check" is outside what the check looks for;
it is not an exception to the Time rule.

#### Test files

Check: `review.time.test_file_waits_on_real_time` (R001).

A test file never needs real time to pass: it drives the injected clock or waits on an event instead. <!-- R001 -->

A test that waits for time to move is slow and flaky, and it hides the same
reach for the system clock in the code it tests.

Bad: a test sleeps until an expiry it is checking arrives.

```rust
#[tokio::test]
async fn lease_expires() {
    let lease = gateway.grant_lease(Duration::from_secs(2));
    std::thread::sleep(Duration::from_secs(3));
    assert!(gateway.renew(lease).is_err());
}
```

Not flagged by this check: a deadline that only bounds a wait for an event, and
fires only when the test is already failing.

```rust
#[tokio::test]
async fn frame_is_delivered() {
    let mut frames = gateway.observe(target());
    let frame = tokio::time::timeout(WAIT_LIMIT, frames.next()).await;
    assert!(matches!(frame, Ok(Some(Frame::Item { .. }))));
}
```

Not flagged by this check: the test runs on tokio's paused time, so the sleep
advances a virtual clock and takes no real time.

```rust
#[tokio::test(start_paused = true)]
async fn heartbeat_waits_its_interval() {
    let task = tokio::spawn(heartbeat(peer.clone()));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(peer.heartbeats(), 2);
    task.abort();
}
```

#### Tests inside production files

Check: `review.time.inline_test_waits_on_real_time` (R002).

A test inside a production file never needs real time to pass: it drives the injected clock or waits on an event instead. <!-- R002 -->

The rule is R001's, for a `#[test]` function or `#[cfg(test)]` module that lives
in a production source file.

Bad: an inline test sleeps until a cursor runs out.

```rust
#[cfg(test)]
mod tests {
    #[test]
    fn cursor_lapses() {
        let cursor = Cursor::issue(Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(80));
        assert!(cursor.has_lapsed());
    }
}
```

Not flagged by this check: the time is a fixed fixture value. It builds data,
and nothing waits for it to move.

```rust
#[cfg(test)]
mod tests {
    #[test]
    fn old_records_are_listed_as_stale() {
        let reference = UNIX_EPOCH + Duration::from_secs(1_768_478_400);
        let record = Record::new_seen_at(reference - Duration::from_secs(40 * 86_400));
        assert!(record.is_stale_against(reference));
    }
}
```

#### Production code

Check: `review.time.production_decides_on_system_clock` (R003).

Production code never makes its own clock source, and never drives the system's own expiry, lifetime or schedule state from the system clock. <!-- R003 -->

A second clock source splits time in two, and state timed by the system clock
cannot be tested without waiting for it.

Bad: a function in production hands out the current time to its callers.

```rust
pub fn current_unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}
```

Bad: an expiry is computed from the system clock.

```rust
let cursor = Cursor { expires_at: Instant::now() + CURSOR_LIFETIME, ..cursor };
```

Not flagged by this check: a timeout that only bounds how long to wait on a
socket. New code still takes it from the injected clock.

```rust
let reply = tokio::time::timeout(REPLY_WAIT, socket.next()).await;
```

Good: a timestamp from the injected clock that records when something happened.

```rust
frame.observed_at = clock.utc_now();
```

### Manual rules and watch items (no automated check)

- **Contract crate stays declarative.** `agentstudio-gateway-contract` declares
  wire and contract types and their validation; it holds no IO, runtime or
  Tokio, and depends on no other workspace crate. (codex-router automates its
  Host-crate counterpart as R004; this rule stays manual until it is measured
  as [Adding a rule](#adding-a-rule) requires.)
- **Names and size.** The mechanical floor is enforced by tests; the reviewer
  also judges the "2–3 words" upper bound and whether a split follows
  responsibility rather than line count.

#### Blocking local rules

##### PROOF-GAP-01 · Missing required proof blocks

- Trigger. Any change whose diff matches a routing row in [Routing](#routing-changed-path--lenses--proof-gates) or a mandatory row in [VERIFICATION.md](VERIFICATION.md) (including [The working day first](VERIFICATION.md#the-working-day-first) for user-visible changes).
- Check. Confirm the author's proof report gives observed proof (tested commit, exact commands, exit codes, counts, and required receipts or captures) for every applicable required gate and verification journey, or a justified N/A where a tier or row does not apply to the change. A missing required proof blocks merge unless an explicit owner waiver is cited naming the waived check and commit.
- Basis. Owner decision of 2026-12-28 (process change 7a): a missing required proof gate blocks even when named as a gap, and only the owner waives a run with the real programs, adopted after changes passed verification, acceptance and review by deferring real-program checks as named gaps.
- What does not satisfy it. Naming a missing required proof as a "named gap", a "Lead-accepted gap" or "deferred to staging"; substituting a unit or fixture run for a required signed-binary or live-preview check; or reporting a pass without commit, command, exit code and counts. (A justified N/A for an inapplicable tier, an explicit owner waiver, or an open `draft` boundary explicitly governed by [VERIFICATION.md](VERIFICATION.md) and [RELEASE.md](RELEASE.md) such as hosted Central `wss://` satisfies this rule.)
- Retire. Only by an owner decision changing the merge bar, or per individual proof check when a required CI gate replaces it.

##### NO-INVENTED-ANSWER-01 · No invented answers when the backend cannot answer

- Trigger. Any diff touching `ui-rs/crates/agstui-opencode-transport/src/**`, `ui-rs/crates/agstui-switchboard-plugin/src/**`, `crates/agstui-driving-core/src/**`, `crates/agstui-projection/src/**`, or `crates/agentstudio-gateway/src/**` that adds or modifies a route handler, RPC/HTTP response builder, projection fallback or UI data mapping.
- Check. For every route, field or state where the gateway, daemon or Router does not supply a value (or the backend call fails or is unsupported), verify the code either refuses the operation as unsupported (`Answer::NotServed`, HTTP error status or explicit refusal notice) or represents the missing value explicitly as unknown (such as `None` or `"not known yet"`). Flag any hardcoded placeholder value (a fixed empty list, zero count/cost/usage, synthetic timestamp or made-up id/name) returned in place of an unavailable backend answer, unless an explicit `Answer::ProtocolFact` cites why the value is a true fact of the local adapter or a documented upstream schema requirement that makes no backend claim.
- Basis. Owner decision of 2026-12-28 (refuse as unsupported or show as unknown when the backend cannot answer), the capability boundary in `crates/agstui-driving-core/src/client_capability.rs` (`Answer::Served` / `Answer::ProtocolFact` / `Answer::NotServed`), and prior misses (`c071b2fd` → `77e780b2` replacing the fixed empty `/api/project` list; `8bde2e88` → `9f99a7e2` and `77e780b2` removing fabricated `AlreadyDecided` approval replies and the placeholder `"Gateway"` model name).
- What does not satisfy it. Returning HTTP `200` with a fixed `[]`, `{}`, `0`, `0.0`, `"default"` or synthetic id when a backend route is unimplemented or unreachable; silently turning a gateway error into an empty list; or asserting only that the UI did not crash without checking refusal or unknown-state output. (A genuine empty list returned by a real backend query, or a documented `Answer::ProtocolFact` about local adapter capabilities, is not an invented answer.)
- Retire. When every unserved OpenCode route and projection field is structurally enforced through `Capability`/`Answer` (with a required gate rejecting unbacked responses) and the remaining zero-filled telemetry fields in `answer_events.rs` and `opencode_transport.rs` are wired to Router data or removed.

#### Watch items (non-blocking until adopted)

Report watch-item observations under `Advisory (watch: <ID>)`, separate from `Blocking` and `Non-blocking` findings; advisory watch items never block merge.
A watch item never downgrades a finding another rule makes `Blocking` or
`Non-blocking`. When both apply to the same gap, report the finding under
its rule and the observation under `Advisory (watch: <ID>)`.

##### TUI-WSS-01 · Hosted Central `wss://` staging cutover and release features

- Trigger. The diff touches
  `crates/agentstudio-gateway/src/remote/{central_tls,central_person_link,person_link_settings,broker_credential_provider,remote_cli_config}.rs`,
  `crates/agentstudio-gateway-core/src/session/gateway_scope.rs`,
  `crates/agentstudio-router-broker/src/peer_transport.rs`,
  `crates/agstui-launcher/src/**`, `crates/agentstudio-daemon/src/**`, or
  transport, launch or release-flag files in `ui-rs/**`. Any PR that changes release flags or
  `.github/workflows/release.yml`, or claims release or cutover proof,
  triggers release or cutover review.
- Check. For ordinary pre-cutover PRs with no release or cutover proof claim,
  record whether the proof report lists “Hosted Central `wss://` (`staging-wss-cutover.md`)”
  as unverified unless it documents a live staging run. Accept equivalent
  wording that explicitly names hosted Central `wss://` as unverified.

  At release or cutover, while
  [staging-wss-cutover.md](.agents/skills/verify-agentswitchboard-tui/references/staging-wss-cutover.md)
  is `draft`, record the open gaps. Once it is `operable`, record whether
  the delivery ran it.
  Look for exact release flags and resolved features excluding `fixture-gateway`,
  `fixture-broker` and all `staged-*`, an active fixture refusal, artifact SHA-256
  fingerprints and strict Developer ID signature checks (team `974QD84WVC`).
  Follow the live `wss://` upgrade on `/ws/cli` (`rxbytes > 0`, `txbytes > 0`)
  through `IssueMachineCapabilityTicket` and the `gateway.sock` bind (`0600`).
  Check that a real session opens from a non-empty picker, renders a non-empty
  transcript and returns to the picker with `F6`.
- Basis. The 2026-12-19 cutover exposed two misses. The `wss://` connection hit
  the 10s `CONNECT_LIMIT` with `rxbytes=0, txbytes=0`. On the release path,
  `SessionRoutes::endpoint_for` returned `None` for `GatewayScope::Machine`
  during that incident. Check machine scope and endpoint resolution in
  `crates/agentstudio-gateway-core/src/session/gateway_scope.rs` on the current build.
- Adoption. Keep this advisory until the owner adopts it or a second qualifying
  miss occurs. When promoted to a `Blocking` or `Non-blocking` rule, cite the
  adopting owner decision next to the promoted rule.
- What does not satisfy it. `staged=none` alone misses independent fixture
  features (`crates/agentstudio-gateway/Cargo.toml:11-17`).
  Require the release feature and refusal checks in
  `scripts/verification/tui/signed-binary-gate.ts`. Neither `debug-broker` nor `staged-authority`,
  `ws://127.0.0.1` loopback, unit or Turmoil suites, ANSI startup bytes or exit
  code 0 establish live release behaviour.
- Retires when an automated cutover gate runs the operable live staging
  `wss://` journey on binaries built with the release features.

##### TUI-WTERM-01 · Compiled TUI interaction and six-grid visual checks

- Trigger. Any change under `scripts/verification/tui/**` or
  `.agents/skills/verify-agentswitchboard-tui/**`, or any visual readiness
  claim, triggers this item. When a verify-skill edit adds no screen driver
  or visual claim, record `Advisory (watch: TUI-WTERM-01): N/A (non-screen verify edit)`.
  The PTY byte boundary applies to the native Rust `agstui-ui` in `ui-rs/`.
- Check. Require zero `tmux` anywhere. Drive the compiled binary with Bun's
  native PTY in `scripts/verification/tui/wterm-pty-session.ts`. Look for
  `@wterm/core`, `@wterm/ghostty` and `@wterm/dom` at `0.6.1`, headless Chrome
  DevTools screenshots (`original-wterm-dom-png`) at `120×36`, `76×30`, `48×24`,
  `48×12`, `40×24` and `32×24`, a resize of the same child and a fresh
  reviewer's inspection of all six grids. Look for a positive count of rendered
  live session rows (`>= 1`) with valid endpoints and zero
  `(endpoint unavailable)` or fallback errors. Check that `Enter` opens the
  selected session, the screen shows a non-empty transcript and `F6` returns
  to the picker.
- Basis. The live picker failed visual and functional checks on 2026-12-19.
  The owner chose six grids without `tmux` and approved the upgrade from
  `0.5.7` to `0.6.1` for flush box drawing (#311), dark/light theme queries
  (`CSI ? 996 n`, #277) and reflow (#240).
- Adoption. The owner's zero-`tmux` rule governs new and cutover verification.
  Until formal rubric adoption into `AGENTS.md`, report a new `tmux` driver
  under `Advisory (watch: TUI-WTERM-01)`. Any false visual or cutover proof
  claim remains `Blocking` under the proof-pyramid rules.
- What does not satisfy it. Legacy `tmux` captures earn no live or visual
  cutover credit. Exclude `@xterm/headless`, `kitty`, reconstructed cell images,
  four-grid runs missing `48×24` or `40×24`, startup bytes and exit-0 smokes.
  An empty picker passes a check that only looks for error strings.
- Retires when CI or the 🔬 Verifier enforces the operable six-grid `@wterm 0.6.1` harness.

##### TUI-CHROME-01 · New or changed persistent UI lines and controls

- Trigger. Any diff touching `ui-rs/crates/agstui-switchboard-plugin/src/**` or `ui-rs/crates/agstui-native-ui/src/**` that adds or alters visible labels, status rows, banners, docks or interactive controls rendered on screen (not backend/transport-only edits and not layout/escaping fixes that leave persistent chrome unchanged).
- Check. Record whether the PR cites an owner-approved UI decision or includes phone- and desktop-width captures showing every added or changed Switchboard line and control on an idle connected screen, so unreviewed chrome does not land through repair orders.
- Basis. Owner feedback of 2026-12-28/29 after Switchboard lines and controls appeared on the phone screen without having been shown to the owner before they were built. Single incident so far with no adopted chrome specification in this repository, so held as an advisory watch item rather than a blocking rule.
- Adoption. Keep advisory until the owner adopts a UI chrome/control specification in this repository or a second qualifying miss occurs.
- What does not satisfy it. Adding new visible Switchboard status lines, banners or controls in a repair PR without naming them or showing phone- and desktop-width captures. Existing adopted screen elements (such as the composer input box, tab bar, and model/agent/mode footer) are not flagged unless the diff adds or changes them.
- Retires when an adopted UI chrome/control specification is checked by review or verification, or when the owner retires this watch item.

## What a nudge means

A nudge is a reason to look, not a verdict. It points at a line and names the
rule that may be broken there; the reviewer reads the code and decides.

- **Finding:** the check thinks the rule is broken here. Confirm or dismiss it,
  with a reason.
- **Uncertain:** the check could not tell. Read the code and decide.
- **Unavailable:** the check could not evaluate that piece; the script lists
  each one with its place. Read it yourself, or run the command-line
  equivalent below.

Every rule here has severity `warn`: no finding or uncertain result changes the
script's exit code. Exit 1 means the checks could not run or did not finish,
including a run with pieces it could not evaluate.

## Running the checks

From the repository root, after `pnpm --dir review install --frozen-lockfile`,
with the change's head checked out:

```sh
node review/src/review-checks.ts --base origin/main --head HEAD
cargo gc nextest run -p workspace-architecture-check
```

The first runs the judged R001–R003 checks on the Rust files under `crates/`
that the change adds, copies, modifies or renames;
[`review/README.md`](review/README.md) describes its output and exit codes.
Judged checks need a model key in `OPENROUTER_API_KEY`, launched under your
secret manager's run command so the key is never printed or stored. Without a
key, judged checks come back unavailable and the script prints the equivalent
`sunstack lint --config review/sunstack.lint.json <files>` command. The second
is the mechanical source-file, layer, manifest and test-support gate.

## Adding a rule

A new judged rule is measured before it is trusted:

1. Write its cases first: code that breaks the rule and code that keeps it.
2. Check the rule against those cases by hand, before any paid run.
3. Have the rule reviewed independently.
4. Run it on a development set, adjust it, then freeze it.
5. Run the frozen rule on a held-out set it has never seen.

[`review/README.md`](review/README.md#adding-a-rule) lists the files a new rule
touches and the order to add them in.
