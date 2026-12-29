# Verification pyramid, guard proofs, and public hygiene

Load this reference from `<merge-base>` for any behavioural or guarded product change, any test or test-support change (`**/*_test.rs`, `crates/*/tests/**`, `crates/agentstudio-test-support/**`, `**/*.test.ts`), and any `review/**`, `REVIEW.md`, `.agents/**`, `.claude/**`, `scripts/**` or fallback path.

## 1. The five-tier verification pyramid

Map the change's behavioural claims across all five tiers. Each tier is observed proof at its real boundary or a justified N/A (for example, a pure state-machine slice with no wiring yet). Omitting a required tier, or moving real-boundary coverage into a mocked layer, is Blocking (see [PROOF-GAP-01](../../../../REVIEW.md#proof-gap-01--missing-required-proof-blocks)).

| Tier | What it proves | Mechanism here | Lane |
| --- | --- | --- | --- |
| 1. Thin core unit | Pure rules, codecs, error handling, edges | Sibling `*_test.rs` in Rust; `*.test.ts` beside TS modules | `cargo gc nextest run -p <crate>`; `bun test` |
| 2. Pure PBT (Hegel) | State-machine invariants, boundary math, sequence rules over generated input, no host | `hegel.workspace = true` (`hegeltest =0.54.3`, `static-engine`); reach receipts through `agentstudio_test_support::ReachTracker` | `cargo gc nextest run -p <crate>` |
| 3. Stateful integration PBT and simulation | Stateful campaigns over real Tokio sockets; deterministic link loss, reorder and reconnect; in-process native TUI store/transport/plugin integration | `tests/integration/main.rs` suites (for example `agentstudio-link-quiche`'s Turmoil and loopback suites) and `ui-rs` integration suites (`agstui-native-ui`, `agstui-opencode-transport`, `agstui-switchboard-plugin`); `turmoil.workspace = true` (`=0.7.2`) | `cargo gc nextest run --workspace`; `cargo nextest run --manifest-path ui-rs/Cargo.toml --workspace --locked` |
| 4. Real built-entry multi-process E2E | The built gateway and the compiled TUI entered at their contractual doors, in separate processes | `scripts/verification/tui/verify-thin-launcher.ts` and `scripts/verification/tui/verify-p2-1-launcher-gateway-chain.ts`; served-behaviour compiled native E2E remains an open `draft (native driver pending)` gap tracked in `verify-agentswitchboard-tui` | Verifier run with private evidence |
| 5. Cold-start declared-target journeys | Signed binaries at a declared commit, driven cold before an affected journey's scope closes | `.agents/skills/verify-agentswitchboard-tui/SKILL.md` | Separate Verifier run |

## 2. Hegel campaign reachability and Turmoil

- Require a reached boundary and an independent oracle. A 100-step campaign starting empty cannot prove eviction on insert 257. Inspect the first victim and surviving order independently of the production fold.

- **Campaign reachability is mandatory.** Generators can starve rare transitions, so a green suite silently tests only trivial branches. A stateful or multi-branch campaign names its required branches in a `ReachTracker`, marks each after the step's assertions pass, and ends with `assert_all_reached()`; its `Debug` output is the receipt.
- **Standalone witnesses never substitute for campaign reachability.** An example test is a targeted oracle, not proof that the campaign reaches that state.
- **H1–H12.** Every property suite is checked against the 12 numbered checks in `sunstack-dev:hegel-review`: narrowed generators, fixed inputs, missing direction, several properties per test, evidence-free properties, tolerance hacks, weakened oracles, `should_panic`/ignored tests, fixed config, untested variants, silent-triage residue, resource bounds in the drawn domain.
- **Deterministic simulation.** Link, reconnect and loss simulations drive Turmoil and the injected clock, with zero wall-clock sleeps (R001–R002).
- **Local fixtures stay local.** Tiers 1–3 over fixture sources and loopback links never prove a remote machine, a hosted service or a live provider.

## 3. Behavioural red/restore for added or modified high-risk guards

- Match the test list and executed names to each feature combination. An outer negative `cfg` can hide the positive refusal case. Demand release evidence with `--release --no-default-features` where the refusal lives there.
- Record a separate failing observation and restored pass per guard, including socket ownership, mode, symlink rejection and cleanup when touched. A single failure can mask the remaining checks.

- Static and stored-literal checks (`workspace-architecture-check`, constant-equality tests) prove structure, not runtime rejection.
- For each distinct added or modified high-risk guard (wire admission, framing and size limits, version checks, observation order and terminal rules, cancellation and lease retirement, publication gating), require an observed behavioural red at the expected assertion (a mutant that keeps schemas intact and breaks the runtime check) and a green restore. A setup error, compile error, wrong assertion or zero executed tests is not a red.

## 4. Test layout and ownership

Check against `AGENTS.md` ("Rust Test Layout", "Test Ownership And Proof"): sibling `*_test.rs`; `autotests = false` with at most one nonempty `tests/integration/main.rs` and `tests/e2e/main.rs`; `tests/README.md` per test folder; shared test code in a `*-test-support` crate reached only through dev-dependencies; no `#[path]` into another crate; no production API widened for a test; files within the 600-line cap; moves preserve ignores, deadlines and process isolation.

## 5. Review and verification apparatus upkeep

- With no `OPENROUTER_API_KEY`, run `env -u OPENROUTER_API_KEY pnpm --dir review run check` and repeat for `lint`, `format:check` and `test` separately. Report keyed nudges as unavailable and follow the combined-policy rule in `REVIEW.md`. Never wait on a key or count apparatus tests as nudges.

- Edits to `REVIEW.md` or `review/**` preserve the R001–R003 markers, statements and examples (unless revised through `REVIEW.md#adding-a-rule`) and pass, credential-free: `pnpm --dir review install --frozen-lockfile`, `run check`, `run lint`, `run format:check`, `run test`.
- `scripts/verification/tui/**` is Verifier-owned apparatus. Its tests run under `bun test`; they prove harness hygiene only.
- When a runnable journey or driver changes, its row in `verify-agentswitchboard-tui` changes in the same PR. Never drop or falsely close a draft or open journey.

## 6. Three-surface public hygiene, skills and leftovers

- Match counts and timings to the exact PR head. Inspect the diff, every commit message and the PR body including screenshots for private repository or deployment names, organization identifiers and local hostnames. Redact before publishing.

- Inspect added diff lines (`git diff <merge-base>..<target> -U0`), commit messages (`git log --format=fuller <merge-base>..<target>`) and the proposed PR description (record it as an open check if not yet supplied). A regex scan is a lead generator; the manual read decides:

  ```sh
  PATTERN='/(Users|home)/[^/ ]+/|op:/{2}|BEGIN [A-Z ]*PRIVATE KEY|bearer [a-z0-9._-]{20,}'
  git diff <merge-base>..<target> -U0 | grep -E '^\+' | grep -nEi "$PATTERN"
  git log --format=fuller <merge-base>..<target> | grep -nEi "$PATTERN"
  ```

  Blocking: local user paths, credential URIs, private keys, tokens, real machine names, internal session IDs, or raw `review-checks.ts` output in any surface. Synthetic fixture IDs and the public signing team ID already in `AGENTS.md` are acceptable.
- Every skill under `.agents/skills/<name>` has a relative symlink `.claude/skills/<name>` → `../../.agents/skills/<name>` resolving inside the repository; an absolute link, an escaping link or a copied directory is Blocking. `SKILL.md` frontmatter parses, `name` matches the folder, and every cited path exists.
- `/target/`, `/.nextest/`, `/tmp/`, `.hegel/`, `node_modules/` and `*.log` stay out of Git (`.gitignore`).

## Watch items (advisory — non-blocking until adopted)

Match the diff to the [watch items in REVIEW.md](../../../../REVIEW.md#watch-items-non-blocking-until-adopted).
Report each observation under `Advisory (watch: <ID>)`, separate from
`Blocking` and `Non-blocking` findings. Watch items never block merge.
A watch item never downgrades a finding another rule makes `Blocking` or
`Non-blocking`. When both apply, report both.

### TUI-WSS-01

Use release or cutover review for PRs that change release flags or
`.github/workflows/release.yml`, or claim release or cutover proof.
Other PRs that trigger this item fall under pre-cutover review.

Pre-cutover, unless the PR proof report documents a live staging run, record
whether it lists “Hosted Central `wss://` (`staging-wss-cutover.md`)” as
unverified. Accept equivalent wording that explicitly names hosted Central
`wss://` as unverified.

At release or cutover, check the status of
[staging-wss-cutover.md](../../verify-agentswitchboard-tui/references/staging-wss-cutover.md).
While it is `draft`, record the open gaps. Once it is `operable`, record
whether the delivery ran it. Look for a run on the
release artifacts with SHA-256 fingerprints, strict Developer ID verification
(team `974QD84WVC`), exact feature flags excluding all fixtures and `staged-*`,
and active fixture refusal.
`staged=none` alone cannot exclude `fixture-gateway` or `fixture-broker`.
Check for `rxbytes > 0` and `txbytes > 0` on `/ws/cli`,
`IssueMachineCapabilityTicket`, a `0600`
`gateway.sock` and the live picker round trip below. Loopback leaves this open.

### TUI-WTERM-01

Any change under `scripts/verification/tui/**` or
`.agents/skills/verify-agentswitchboard-tui/**`, or any visual readiness
claim, triggers this item. When a verify-skill edit adds no screen driver
or visual claim, record `Advisory (watch: TUI-WTERM-01): N/A (non-screen verify edit)`.

For screen verification changes or visual readiness claims, check that the Bun
native PTY driver (`wterm-pty-session.ts`) runs the compiled native `agstui` /
`agstui-ui` binary directly with zero `tmux` anywhere.
Look for `@wterm/{core,dom,ghostty} 0.6.1`, same-child resize and a fresh
reviewer's inspection of headless Chrome DevTools `original-wterm-dom-png`
captures at `120×36`, `76×30`, `48×24`, `48×12`, `40×24` and `32×24`.
Check for at least one rendered live session with a valid endpoint and no
`(endpoint unavailable)` or fallback errors. Checking only for errors lets an
empty picker pass.
Look for `Enter` opening the selected session, a non-empty rendered transcript
and `F6` returning to the picker.
