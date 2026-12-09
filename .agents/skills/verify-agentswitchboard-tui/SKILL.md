---
name: verify-agentswitchboard-tui
description: "Use when verifying a declared agentswitchboard-tui target: the compiled agstui TUI against the signed local agentstudio-gateway (Stage 1 V1/V4/V10/V11/V12 journeys) or against the Quinn proof peer, or the gw/DEL-03 link's signed V5/V6/V8/V13 suites, with sha-pinned signed binaries and private receipts. Not for delivery acceptance, code review (review-agentswitchboard-tui) or product repairs."
---

# Verify agentswitchboard-tui

Drive the compiled `agstui` binary (built from `apps/agentswitchboard-tui` on the vendored OpenCode TUI) in isolated tmux terminals against a real gateway process, and decide each journey from the screen, the app trace, the gateway log and the receipt. The lasting drivers live in `scripts/verification/tui/` and, for the `gw/DEL-03` link, `scripts/verification/link/`; this skill keeps no copy of them. Run from the repository root of the declared worktree.

**Stage 1: operable with signed, pre-supplied binaries. Quinn: draft.** At target `43fb499a2630edb875e841e3ac88ee7603434ff4`, all 14 Stage 1 outcomes passed with `qualifiedSigned: true`. The exact observed command and target are in `tmp/m3-verification/hygiene/stage1-signed-presupplied.json`; binary digests, signatures and outcomes are in `tmp/m3-verification/hygiene/stage1-signed-presupplied/receipt.json`. The default automatic signed-build attempt failed with “A timestamp was expected but was not found”; that build route remains blocked in the observed environment. This journey result does not close the foundation's suite or acceptance gaps.

## Declared target

The Implementer declares the target; the Verifier observes exactly it.

- A declaration names the worktree, the branch, the commit SHA, and how to build. Build only from that commit, in that worktree's normal `target/`. Further work goes to another branch or worktree until the Verifier reports, so the target never moves mid-run.
- Every executable is pinned by absolute path and SHA-256. Drivers re-check the digest at the start and the end of a run (`verifyDigest`); a changed digest fails the run.
- Expected outcomes come from the adopted source for the slice (its plan or spec, and the contract under `crates/agentstudio-gateway-contract/contract/`), never from what the app shows today.

## Signed binaries only

Never launch a freshly built binary unsigned on a developer Mac: macOS re-verifies each new ad-hoc executable, and these journeys launch many. Signing uses the Developer ID of team `974QD84WVC`.

- `verify-stage1-local-gateway.ts` builds and signs both binaries itself (`dev.shravansunder.agstui.debug`, `dev.shravansunder.agentstudio-gateway.debug`) and records `codesign -dv` in its receipt. Do not pass `--no-sign` on a developer Mac.
- If automatic Stage 1 signing fails on timestamping, prepare binary copies using the existing offline debug signing runner, then pass their post-signing digests:

  ```sh
  bun apps/agentswitchboard-tui/build.ts <abs-evidence>/bin/agstui
  cargo gc build -p agentstudio-gateway
  cp target/debug/agentstudio-gateway <abs-evidence>/bin/agentstudio-gateway
  scripts/tooling/cargo_debug_signing_runner.sh --sign-only <abs-evidence>/bin/agstui <abs-evidence>/bin/agentstudio-gateway
  shasum -a 256 <abs-evidence>/bin/agstui <abs-evidence>/bin/agentstudio-gateway
  bun scripts/verification/tui/verify-stage1-local-gateway.ts --app <abs-evidence>/bin/agstui --app-sha256 <app hex> --gateway <abs-evidence>/bin/agentstudio-gateway --gateway-sha256 <gateway hex> --output <new abs-evidence>
  ```

  The driver verifies both supplied signatures and requires team `974QD84WVC` before any journey. An explicitly commissioned sandbox `--no-sign` run is apparatus evidence only: preserve `qualifiedSigned: false` and `UNQUALIFIED RUN`; it cannot satisfy signed product proof.
- For `verify-quinn-fixture.ts`, build and sign first:

  ```sh
  bun apps/agentswitchboard-tui/build.ts <abs-evidence>/bin/agstui
  scripts/tooling/cargo_debug_signing_runner.sh --sign-only <abs-evidence>/bin/agstui
  cargo gc build -p agentstudio-gateway-proof
  cp target/debug/agentstudio-gateway-proof <abs-evidence>/bin/agentstudio-gateway-proof
  scripts/tooling/cargo_debug_signing_runner.sh --sign-only <abs-evidence>/bin/agentstudio-gateway-proof
  codesign -dv <abs-evidence>/bin/agstui <abs-evidence>/bin/agentstudio-gateway-proof
  shasum -a 256 <abs-evidence>/bin/agstui <abs-evidence>/bin/agentstudio-gateway-proof
  ```

  `codesign -dv` must show team `974QD84WVC`, not `adhoc,linker-signed`. If signing fails, stop; never run it unsigned.

## Prerequisites

- Bun, `tmux` and `lsof` on `PATH` (`fixture-terminal.ts` refuses to start without tmux and lsof).
- `vendors/opencode` checked out at the pinned commit with its dependencies installed (the app and client resolve `vendors/opencode/packages/*/node_modules`). The vendor tree is read-only: install, never edit.
- A private evidence directory you own, given as an absolute path. Every receipt and capture stays there, outside Git and outside every `target/`.

## Journeys

| Journey | Driver and command | Deciding evidence |
| --- | --- | --- |
| Stage 1 local gateway: recorded turns and plugins, V1 tool rows and unsafe integers, V4 framing and 384 KiB limit, V10 SSE reconnect, V11 banner transitions, V12 scripted fault and silent/order schedules (observed with signed, pre-supplied binaries) | `bun scripts/verification/tui/verify-stage1-local-gateway.ts --output <abs-evidence> [--app <abs> --app-sha256 <hex>] [--gateway <abs> --gateway-sha256 <hex>]`; composes `v1-v4-compiled-checks.ts`, `v10-v11-compiled-schedules.ts`, `v12-compiled-schedules.ts`, `v12-silent-and-order-schedule.ts` | `PASS <outcome>` lines and `<abs-evidence>/receipt.json` (`qualifiedSigned: true`, `exit: 0`, `passed`, per-schedule steps, binary hashes and codesign details); screen captures and `gateway.log` under the evidence tree. Always pass `--output`: without it the driver deletes its temporary evidence. |
| Quinn fixture: two terminals with peer-only history and live, held cut and marker-only release, admitted early loss, same-renderer late loss, untrusted peer (draft) | `bun scripts/verification/tui/verify-quinn-fixture.ts --app <abs> --app-sha256 <hex> --proof <abs> --proof-sha256 <hex> --output <new abs dir>` | Five `PASS` lines and `<output>/receipt.json` (`exit: 0`); gateway and peer logs correlated per observation (`fixture-receipts.ts`). Real loopback Quinn; no remote machine. |
| `gw/DEL-03` the link (draft): V5 pure codec and machines (link-wire, link-core: unit tests and Hegel campaigns with required reach); V6 real `GatewayLink` and `DaemonLink` on a Turmoil simulated network, the gateway queue and floor-refusal delivery; V8 stock tokio-quiche 0.23.0 with BBR v2 on loopback UDP (socket boundaries, shaped path, two signed peer processes); V13 wrong builds on real sockets, each failing its owning oracle | `bun scripts/verification/link/verify-gw-del03-link.ts --output <abs-evidence> [--hegel-seed <u64>] [--turmoil-seed <u64>]`; runs `cargo gc nextest run -p agentstudio-link-wire -p agentstudio-link-core -p agentstudio-link-quiche --features test-support --no-fail-fast --no-tests fail` through the signing runner. Journeys follow each crate's `tests/README.md`. `--no-sign` is refused: there is no unsigned mode | One `PASS <journey>: <passed>/<tests> tests passed` line per V5, V6, V8, V13 and `<abs-evidence>/receipt.json`: `qualifiedSigned`, `teamIdentifier: "974QD84WVC"`, `head`, `start` and `end` (HEAD and `trackedClean` at each), `hegelSeed` and `turmoilSeed` (the one seed every campaign printed, equal to the requested one), `exit`, `passed`, `outcomes`, per-journey counts, every launched binary's path, SHA-256 and `codesign -dv`, `problems`, and `logs` (`nextest-list.json`, `nextest-run.log`). It fails closed (`exit: 1`, no `PASS` lines) if any listed test lacks a lone `PASS`, a test belongs to no journey, a journey runs no test, the seeds disagree, or any launched binary is not strictly verified, non-ad-hoc and signed by `974QD84WVC` with the runner's identifier; and it fails closed with `qualifiedSigned: false` if the tree has tracked changes at the start (it then runs nothing) or the end, HEAD moves, or any launched binary changes between the run's start and its end: test binaries by SHA-256, and `link-daemon-peer`/`link-gateway-peer` by code-directory hash, because cargo copies them up again and the signing runner re-signs them at every launch (new bytes, same code). Apparatus tests: `bun test scripts/verification/link`. |
| Apparatus self-tests | `bun test scripts/verification/tui` (`fixture-receipts.test.ts`, `mutant-error-oracle.test.ts`) | Harness hygiene only; never product proof. |

Planned, not yet present: the driver for `gw/DEL-07` (`SessionCopyCache`, `MessageAssembler`). Add its row, marked draft, in the same change that adds the driver.

## Cleanup

The drivers stop the processes and tmux servers they start (`stopProcess`, `TerminalHarness` cleanup, on its own socket). Confirm afterwards that no `agstui`, `agentstudio-gateway` or `agentstudio-gateway-proof` process from this run remains, by the PIDs recorded in the evidence, never by name. Keep the evidence directory; delete only the binaries you copied into it once the receipt is reported.

## Return

Return the declared target (worktree, branch, commit), each binary's path, SHA-256 and codesign identity, the exact commands with exit codes, each journey's outcome lines, and where its receipt lives. Mark each claim supported, unsupported or unknown, naming harness defects and unreachable routes separately. A driver defect goes to the driver's owner with the command, output and commit; product repairs go to the Implementer. Acceptance remains with the Lead.
