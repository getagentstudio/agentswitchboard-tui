# Verifying an agentswitchboard-tui change

## Where the rules are read from

Before declaring verification complete, the 🔬 Verifier reads this index and
`.agents/skills/verify-agentswitchboard-tui/**` at the destination commit
before the change, as defined in [REVIEW.md](REVIEW.md). Use
`git show <merge-base>:<path>` and record the resolved SHA. Evaluate proposed
rule changes separately. Run the checks on the candidate.

## The working day first

Every change a person can see: walk [the working day](.agents/skills/verify-agentswitchboard-tui/references/working-day.md) in the [preview](https://github.com/agentswitchboard/agent-collaboration/blob/main/verification/preview/REVIEWER.md) with real Claude, Codex and Antigravity, at phone and desktop width. The preview walks most steps by itself and its report names the ones it did not; walk those by hand when the change touches them. The recorded journeys below come after it.

## Changed paths and mandatory verification

Apply every matching row, after the proof gates in
[REVIEW.md](REVIEW.md#routing-changed-path--lenses--proof-gates). Use the
[Journeys table](.agents/skills/verify-agentswitchboard-tui/SKILL.md#journeys)
for the command, fixtures and limits of each driver.

| Changed paths | Required evidence |
| --- | --- |
| `ui-rs/**`, `crates/agstui-projection/**`, `crates/agstui-driving-core/**` | [Native journeys](.agents/skills/verify-agentswitchboard-tui/references/native-wterm-journeys.md) in `core` and at all six grids, and the [Stage 1, paging and daily journeys](.agents/skills/verify-agentswitchboard-tui/references/stage1-paging-journeys.md). Open the pictures. |
| Approval or question display and answers, in any crate | The `daily` group of the [Stage 1, paging and daily journeys](.agents/skills/verify-agentswitchboard-tui/references/stage1-paging-journeys.md) and the `core` group of the [native journeys](.agents/skills/verify-agentswitchboard-tui/references/native-wterm-journeys.md). |
| Session commands, `/btw` or the archived picker toggle | [Slice 3 command journeys](.agents/skills/verify-agentswitchboard-tui/references/slice3-command-journeys.md) at its three grids. |
| Queued prompts or queue actions, in any crate | The `daily` group of the [Stage 1, paging and daily journeys](.agents/skills/verify-agentswitchboard-tui/references/stage1-paging-journeys.md) and the `core` group of the [native journeys](.agents/skills/verify-agentswitchboard-tui/references/native-wterm-journeys.md). |
| `crates/agentstudio-link-*/**` | `verify-gw-del03-link.ts` with its recorded seeds. |
| `crates/agentstudio-router-broker/**` | The P2-3a broker suites in the [Journeys table](.agents/skills/verify-agentswitchboard-tui/SKILL.md#journeys) (`cargo gc nextest run -p agentstudio-router-broker --features fixture-broker --locked --no-tests fail`, plus the `broker_sockets` integration suites in `agentstudio-gateway` and `agentstudio-daemon` with `--features fixture-broker`). |
| `crates/agentstudio-daemon/**`, `crates/agentstudio-gateway/**`, `crates/agentstudio-gateway-core/**`, `crates/agentstudio-gateway-contract/**` | The staged daemon and staged gateway suites in [AUTOMATIONS.md](AUTOMATIONS.md#local-commands) (plus `cli_live_link` and `cli_gateway_redial` under `--features staged-authority` in the [Journeys table](.agents/skills/verify-agentswitchboard-tui/SKILL.md#journeys)), and the [Stage 1, paging and daily journeys](.agents/skills/verify-agentswitchboard-tui/references/stage1-paging-journeys.md) (fixture gateway only). |
| `crates/agstui-launcher/**`, `crates/local-peer-auth/**`, signing or release tooling | `verify-thin-launcher.ts`, `verify-p2-1-launcher-gateway-chain.ts` and `stage-signed-tui-testdrive.ts`. |
| A claim about switching or paging time between two Macs | [Two-Mac switching](.agents/skills/verify-agentswitchboard-tui/references/two-mac-screen-switching.md). It needs a declared second Mac. |
| Hosted Central `wss://` | [Staging cutover](.agents/skills/verify-agentswitchboard-tui/references/staging-wss-cutover.md). It is a `draft` until it is driven live; see [RELEASE.md](RELEASE.md) for authorization and the read-only fallback. |
| `scripts/verification/**` | `bun test`, and one signed run of each changed driver. |

## What the verification receipt must contain

Name the tested commit SHA, the target and the rule source. Include exact
commands, exit codes, observed outputs, counts, each signed binary's digest and
any gap. A driver's `FINDINGS` or `FAIL` is not a pass. A missing route leaves
the corresponding behaviour unverified.

## CI boundary

[AUTOMATIONS.md](AUTOMATIONS.md) says what each job proves. CI runs on Linux:
it never supplies the signed Apple Silicon journeys above.
