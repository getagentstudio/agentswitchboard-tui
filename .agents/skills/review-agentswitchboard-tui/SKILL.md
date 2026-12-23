---
name: review-agentswitchboard-tui
description: "Repository review criteria for agentswitchboard-tui diffs and PRs: route changed paths to gateway/contract, TUI/client, architecture ratchet, verification pyramid and public-hygiene checks. Use with the commissioned review procedure; not for running automated nudges (sunstack-review-checks) or declared-target journeys (verify-agentswitchboard-tui)."
---

# Review an agentswitchboard-tui change

Every reviewer (Claude, OpenAI, Gemini or human) must load the full rubric from `<merge-base>` before judging a diff. Use the commit defined in [Where the rules are read from](../../../REVIEW.md#where-the-rules-are-read-from) and report its SHA.

- **Who owns what.** The commissioned review procedure (for agents, `role-reviewer`) retains check selection, reviewer independence and the final report. This skill, `AGENTS.md`, [REVIEW.md](../../../REVIEW.md), `.agents/skills/sunstack-review-checks/**`, [DI and portability](references/di-and-cross-platform.md), [references/verification-and-hygiene.md](references/verification-and-hygiene.md), `review/sunstack.lint.json` and `review/rules/review.rules.json`, all read from the trusted base revision (`<merge-base>`), are extra source criteria for that procedure.
- **Automated checks.** Running `node review/src/review-checks.ts` (R001–R003) and the mechanical `workspace-architecture-check` gate belongs to [sunstack-review-checks](../sunstack-review-checks/SKILL.md).
- **Live verification.** Driving declared-target journeys belongs to [verify-agentswitchboard-tui](../verify-agentswitchboard-tui/SKILL.md). This skill judges whether the reported proof covers the claim.
- **Conflicts.** When this skill, `REVIEW.md`, `AGENTS.md` and the commissioned procedure disagree, report the conflict and the sources on each side.

## Inputs

- The commissioned `<target>` and `<merge-base>` revision IDs as resolved by the commissioned procedure. Never substitute ambient `HEAD`.
- Every reviewer (Claude, OpenAI, Gemini or human) reads `AGENTS.md`, `REVIEW.md`, this skill, all its references and the automated rubric files listed above from `<merge-base>` with `git show <merge-base>:<path>`. If `<target>` edits `AGENTS.md`, `REVIEW.md`, `review/**`, `.agents/skills/**` or `crates/workspace-architecture-check/**`, review those edits separately as proposed policy. A candidate never lowers its own bar. When no rubric exists at `<merge-base>` (the first introduction), evaluate the proposed rubric under the governing commission and the owner's sunstack-dev standards.
- The governing spec, plan or commission for the change.
- The author's proof report and public metadata (commit messages and proposed PR description; record PR-description inspection as open if not yet supplied).

## Workflow

1. **List the surface.** `git diff --no-renames --name-only <merge-base>..<target>`; match every path to all matching rows of the routing table in `REVIEW.md` (fallback row for anything else, so no path goes unchecked).
2. **Apply every matching checklist.** Load [DI and cross-platform checks](references/di-and-cross-platform.md) from `<merge-base>` for `crates/agentstudio-gateway/**`, `crates/agentstudio-gateway-contract/**`, `crates/agentstudio-link-*/**`, `crates/agentstudio-router-broker/**`, `crates/agentstudio-daemon/**`, `crates/agstui-launcher/**`, `crates/local-peer-auth/**`, `ui-rs/**`, `Cargo.toml`, `Cargo.lock`, `.cargo/**` or any cryptographic change. Every behavioural or guarded product change, every test or test-support change, and every `review/**`, `REVIEW.md`, `.agents/**`, `.claude/**`, `scripts/**` or fallback path loads [references/verification-and-hygiene.md](references/verification-and-hygiene.md) from `<merge-base>`.
3. **Rebuild the obligation.** Locate the governing spec, plan or commission. Write down what must be true afterwards; the author's checklist is evidence, not the obligation.
4. **Open the source on `<target>`** for every check you apply. A path, crate, script or literal named here must still exist; if it moved, follow it; if it is gone, report a stale criterion.
5. **Run or audit the automated checks** through `sunstack-review-checks` (or, on combined policy + Rust edits, the trusted-base receipt `REVIEW.md` describes). Every nudge or unevaluated piece gets a decision.
6. **Audit proof against the claim** with the reference: every tier of the pyramid accounted for, Hegel campaign reachability through `ReachTracker`, the 12 `hegel-review` checks (H1–H12), observed red and green restore for each changed high-risk guard, and three-surface redaction.
7. **Grade every finding** with `REVIEW.md` severity. Give the repository-relative `path:line` on `<target>`, the rule and its source, the wrong behaviour or exposure, and `Blocking` or `Non-blocking`. Report watch items separately under `Advisory (watch: <ID>)`. They never block merge. A watch item never downgrades a `Blocking` or `Non-blocking` rule. Report both when both apply.
8. **Report checked and unchecked surfaces**, including anything you could not run or open. Record whether each watch item triggered.

## Area checklists

For gateway, link, daemon, broker, launcher and terminal changes, use [DI and cross-platform checks](references/di-and-cross-platform.md). Report which clients can still run (D175), which signing and trust boundaries changed (D130) and the proof for each.

- **Contract crate** (`crates/agentstudio-gateway-contract/**`): declarative only (no IO, runtime or Tokio; no workspace dependency); closed wire shapes; exact `u64` positions; preserve `contract/router-read-contract/recorded-turns.json` and run crate + Rust consumer (`agstui-projection`, `agstui-driving-core`, `agstui-opencode-transport`) tests. **Open gap:** `contract/**` JSON schema export parity (`examples/export_contract.rs`) currently has no automated drift check (recorded unguarded gap).
- **Gateway** (`crates/agentstudio-gateway/**`): observation order and terminal rules stay in `unix_http/observation_order.rs`; cancellation retires the source; frames stay bounded; no new system-clock reads (R001–R003).
- **Native Rust TUI** (`ui-rs/**`): built on stock OpenCode `cli-rs` public interfaces (never a vendor patch); `unsafe_code = "forbid"`; zero direct `ring`; zero `opencode-tui`/`opencode-plugin` `ts`/`script` features; `agstui-switchboard-plugin` standalone check, `cargo deny --manifest-path ui-rs/Cargo.toml check`, and `verify-release-licenses.ts --mode ci` green.
- **Architecture** (`crates/workspace-architecture-check/**`, `architecture/**`): the cycle baseline only shrinks; every crate has a layer row; thresholds (600 lines, single-word floor, entry-point list; `GRANDFATHERED_SINGLE_WORD_PATHS` is empty `&[]`) change only with an owner decision.
- **Manifests and tooling** (`Cargo.toml`, `.cargo/**`, `deny.toml`, `clippy.toml`, `bunfig.toml`, `scripts/tooling/**`): 34 denied Clippy lints and `unsafe_code = "forbid"` intact; `hegeltest =0.54.3` and `turmoil =0.7.2` pins shared from the workspace; `cargo deny check` clean; the signing runner fails closed.
- **Thin launcher and peer authentication** (`crates/agstui-launcher/**`, `crates/local-peer-auth/**`): `thin_launcher_policy.rs` anti-bloat ratchets intact (exact leaf transitive dependency closure, zero proc-macros/features/`build.rs`, `<= 350` non-test LOC / `<= 3` files for `agstui-launcher`, `<= 390` non-test LOC / `<= 2` files for `local-peer-auth`, zero `#[allow]`/`#[expect]` in `agstui-launcher`, sole `unsafe_code = "deny"` exception in `local-peer-auth` with exact workspace lint parity in `manifest_standards.rs`); empty-entitlement `{}` enforcement on `agstui-ui` (refusing `allow-jit` and `get-task-allow` before exec); pure-Rust FD 3 crossed-frame seam (`rust_fd3_client_survives_crossed_frames_then_rejects_future_id`) + Hegel campaign green; route any production-cutover or trust-boundary change through `initiative/D171` As-Built Trio Frontier Security Counsel.

## Evidence rules

- On each correction, reopen the changed lines, their callers and affected proofs at the new target. Check for new failures even when the original finding closes. Treat actual credential disclosure and staging controls that escape their authorized scope as Blocking.

- Cite only files, symbols and commands verified on `<target>` or `<merge-base>`. Never cite an unmerged branch path as present.
- Keep evidence classes distinct: structural checks (`workspace-architecture-check`, `cargo deny`) prove structure, not runtime behaviour; automated nudges are leads, never verdicts; unit, Hegel and Turmoil suites prove local deterministic behaviour only; apparatus tests (`review/`, `scripts/verification/tui/*.test.ts`) prove harness hygiene, not product behaviour.
- Keep review scratch and receipts outside Git. Quote no secrets, private identifiers, machine names or local user paths.

## Keep the criteria current

Keep the D175 dependency and D130 signing checks until the protected path retires or a required gate proves the same refusals on every affected platform. A host-only compile leaves the runtime checks open.

| If the diff changes | Re-check |
| --- | --- |
| `review/sunstack.lint.json`, `review/rules/review.rules.json`, or R001–R003 in `REVIEW.md` | Rulebook pointers and `review/` test contracts |
| `Cargo.toml`, `.cargo/config.toml`, `build.rs`, `ml_dsa_identity.rs`, `peer_pop.rs` or `thin_launcher_policy.rs` | Recheck native linkage, identity and signing algorithms, sealed `__info_plist` identity, port boundaries and launcher obligations in the DI checklist |
| `Cargo.toml` workspace members or lints | Layer table in `crate_layers.rs`; routing tables in `REVIEW.md` and this skill |
| `crates/workspace-architecture-check/src/source_file_policy.rs` | File-size and naming statements in `AGENTS.md`, `REVIEW.md` and this skill |
| `architecture/module-cycle-baseline.json` | Ratchet statements in `AGENTS.md` and `architecture/README.md` |
| `scripts/tooling/cargo_debug_signing_runner.sh` | Signing identifiers in `AGENTS.md` |
| `scripts/verification/tui/**` | Journey rows in `verify-agentswitchboard-tui` (open/draft status preserved) and `TUI-WTERM-01` in `REVIEW.md` and `references/verification-and-hygiene.md` |
| `crates/agentstudio-gateway/src/remote/{central_tls,central_person_link,person_link_settings,broker_credential_provider,remote_cli_config}.rs`, `crates/agentstudio-gateway/src/session/gateway_scope.rs`, `crates/agentstudio-router-broker/src/peer_transport.rs`, `crates/agstui-launcher/src/**`, `crates/agentstudio-daemon/src/**` or `.agents/skills/verify-agentswitchboard-tui/references/staging-wss-cutover.md` | Re-check `TUI-WSS-01` and the `draft` or `operable` status of `staging-wss-cutover.md` in `REVIEW.md`, `references/verification-and-hygiene.md` and `verify-agentswitchboard-tui`. |

## Not this skill's job

- Editing candidate product code to make a check pass; report the finding instead.
- Running the automated checks directly (use `sunstack-review-checks`) or driving declared targets (use `verify-agentswitchboard-tui`).
- Choosing a delivery's proof plan, or accepting or merging the delivery.

## Completion

Done when every changed path is matched to all its routing rows and their checks (or listed as unchecked), every automated nudge or unevaluated item has a disposition, every finding has an anchor, source, consequence and severity, every conflict between sources is reported, and every triggered watch-item observation is recorded under `Advisory (watch: <ID>)`.
