---
name: verify-agentswitchboard-tui
description: "Use when verifying a declared agentswitchboard-tui target: the compiled agstui TUI against the signed local agentstudio-gateway (Stage 1 V1/V4/V10/V11/V12 journeys, gw/DEL-07 V7 paging and V14 search journeys) or against the Quinn proof peer, with sha-pinned signed binaries and private receipts. Not for delivery acceptance, code review (review-agentswitchboard-tui) or product repairs."
---

# Verify agentswitchboard-tui

Drive the compiled `agstui` binary (built from `apps/agentswitchboard-tui` on the vendored OpenCode TUI) in isolated tmux terminals against a real gateway process, and decide each journey from the screen, the app trace, the gateway log and the receipt. The lasting drivers live in `scripts/verification/tui/`; this skill keeps no copy of them. Run from the repository root of the declared worktree.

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
| Stage 1 local gateway: recorded turns and plugins, V1 tool rows and unsafe integers, V4 framing and 384 KiB limit, V10 SSE reconnect, V11 banner transitions, V12 scripted fault and silent/order schedules (observed with signed, pre-supplied binaries) | `bun scripts/verification/tui/verify-stage1-local-gateway.ts --output <abs-evidence> [--mode stage1] [--app <abs> --app-sha256 <hex>] [--gateway <abs> --gateway-sha256 <hex>]`; composes `v1-v4-compiled-checks.ts`, `v10-v11-compiled-schedules.ts`, `v12-compiled-schedules.ts`, `v12-silent-and-order-schedule.ts` | `PASS <outcome>` lines and `<abs-evidence>/receipt.json` (`qualifiedSigned: true`, `mode`, `exit: 0`, `passed`, per-schedule steps, binary hashes and codesign details); screen captures and `gateway.log` under the evidence tree. Always pass `--output`: without it the driver deletes its temporary evidence. |
| gw/DEL-07 V7 paging and copy (draft): a 60-message session opens with one newest-20 page and one source read and nothing prefetched; a live change to an item not yet loaded is held in the Gateway copy and drawn when two PageUp scrolls (pages of 20) load it; detaching drops the copy | the same driver with `--mode v7` (or `--mode all`); journey in `v7-v14-compiled-journeys.ts` (`runCompiledV7Journey`) | `PASS V7 compiled:` lines; `gateway_stats` counters read over the socket (`pageRequestsTotal`, `sourceReadsTotal`, `unloadedChangesCurrent`, `copyBytesCurrent`, `copyBytesPeak`) and recorded as `v7Counters` in the receipt; `compiled-v7/v7-gateway.log` dispatch lines (`selector=Newest messages=20`, `selector=OlderThan ... messages=20`); terminal captures under `compiled-v7/terminal/` |
| gw/DEL-07 V7 grouped messages and short byte-limited pages (draft): 30 messages alternating user questions and assistant groups (shell tool call + answer + usage reading joining the group); the Gateway starts with `--page-bytes` set from the fixture's own item sizes to fit exactly the newest six whole messages; the 20-message first page comes back short with its cursor at the sixth message's start, every older cursor resumes at a message start (never inside a group), and at medium verbosity the tool call draws with its answer | the same driver with `--mode v7` (or `--mode all`); journey in `v7-v14-compiled-boundaries.ts` (`runCompiledV7GroupedShortPage`) | `PASS V7 compiled grouped:` and `PASS V7 compiled short page:` lines; `compiled-v7-grouped/v7g-gateway.log` (`gateway-copy-limits ... page_bytes=<n>`, one `selector=Newest messages=20`, each `OlderThan { ... before: DecimalPosition(<message start>) }`); captures `v7g-v7g-grouped.txt` (`echo step-30` with `Answer 30`) and `v7g-v7g-first.txt` (the oldest question with the `echo step-2` group) |
| gw/DEL-07 V7 reader cancellation, retry, close and reload (draft): the Gateway starts with `--page-bytes` fitting the newest 25 of 60 messages and the fixture holds every source read 1.5 s; a test-only extra plugin (`--extra-plugin`) loads one older page with OpenCode's own `loadMore` (F5) and cancels it (F6); the held source read is cancelled, no page is answered or served and the copy does not grow; the same cursor then reads that older page on retry; closing with the next older read held drops the copy and it stays empty past the hold; a reopened session reads one fresh newest-20 page and rebuilds the copy at exactly the first open's size | the same driver with `--mode v7` (or `--mode all`); journey in `v7-v14-compiled-cancellation.ts` (`runCompiledV7CancelAndReload`) | `PASS V7 compiled cancel:`, `retry:`, `close:` and `reload:` lines; `compiled-v7-cancel/v7c-gateway.log` (`fixture-read-cancelled kind=page`, the retried `OlderThan { ... before: DecimalPosition(41) }`, one `selector=Newest messages=20` after the reload); app traces `terminal/v7c.jsonl` (`page-served` rows) and `terminal/v7c-reload.jsonl`; counters recorded as `v7CancelCounters` in the receipt |
| gw/DEL-07 V7 and V14 wrong builds forced red (draft; the Stage 1 `F5` pattern): a history-eager build (an extra plugin calling `loadMore(all)` as soon as the session opens) must fail the V7 open oracle (`openOnDemandVerdict`: one newest-20 page and nothing more without a scroll), and an offer-every-deep-hit build (an extra plugin opening every `target alpha` hit) must fail the V14 deep-hit oracle (`deepHitOfferVerdict`: no hit deeper than 600 reaches the shim's open); the right-build V7 and V14 journeys pass the same oracles | the same driver with `--mode v7`, `--mode v14` or `--mode all`; journey in `v7-v14-compiled-wrong-builds.ts` (`runCompiledWrongBuilds`), oracles in `v7-v14-compiled-journeys.ts` | `PASS V7 compiled wrong build:` (verdict names the `selector=OlderThan ... messages=200` read) and `PASS V14 compiled wrong build:` (verdict names the `601`-deep offer and the shim's `tooDeep` answer); verdicts recorded as `wrongBuildVerdicts` in the receipt; `compiled-wrong-builds/eager-gateway.log`, `offer-gateway.log`, `terminal/offer.jsonl` (`search-open-armed depthAtCut=601`) |
| gw/DEL-07 V14 TUI search (draft): palette “Switchboard: Search sessions”; typing `builds` cancels the held `build` source search and no late `build` result reaches the page; ctrl+e draws the hit's context from an around page; up/down select; the 601-deep hit is shown too deep and asks the Gateway nothing; ctrl+o on the 600-deep hit arms one `NewestThroughHit` response of at most 600 messages, and OpenCode's own `/timeline` → Message Actions → Jump lands on it | the same driver with `--mode v14` (or `--mode all`); journey in `v7-v14-compiled-journeys.ts` (`runCompiledV14Journey`) | `PASS V14 compiled:` lines; `compiled-v14/v14-gateway.log` (`fixture-read-cancelled kind=search`, no `words="build" hits=` line, exactly one `selector=NewestThroughHit ... messages=600` dispatch); captures `v14-v14-context.txt`, `v14-v14-601-refused.txt` (the refusal drawn twice: hit row and open line) and `v14-v14-landed.txt` (the hit as a `┃` transcript row with both dialogs closed) |
| gw/DEL-07 V14 stale response (draft): a hit offered at 600 deep is pushed past 600 by a scripted live batch (`SIGUSR1`, 5 messages) before ctrl+o; the plugin arms the open, the Gateway's fresh cut refuses the bounded `NewestThroughHit` response, the shim serves an ordinary page instead, and the search page reports the hit was not opened | the same driver with `--mode v14` (or `--mode all`); journey in `v7-v14-compiled-boundaries.ts` (`runCompiledV14StaleOpen`) | `PASS V14 compiled stale response:` line; `compiled-v14-stale/v14s-gateway.log` in order: `fixture-live-batch items=5`, one `selector=NewestThroughHit ... messages=600`, then an ordinary `selector=Newest messages=20`; captures `v14s-v14s-transcript.txt` (`Message 705`) and `v14s-v14s-declined.txt` (“The hit moved deeper than 600 messages; it was not opened.”) |
| gw/DEL-07 V14 refresh racing a search-open (draft): 700 messages, every source read held 500 ms; a test-only extra plugin refreshes the session (F5: OpenCode's own `invalidate` and `sync`); (1) a refresh held while ctrl+e reads the hit's context: one around read, and the transcript takes only the refresh's page; (2) a refresh held when ctrl+o arms the open: the refresh gets an ordinary page, the plugin's own load gets the one bounded response (600 rows, committed last) and OpenCode's timeline jump lands on the hit; (3) a refresh started while the claimed load is still reading: exactly one bounded response per open, the refresh reads an ordinary page and commits last, and the settled timeline is one contiguous newest run | the same driver with `--mode v14` (or `--mode all`); journey in `v7-v14-compiled-cancellation.ts` (`runCompiledV14RefreshRace`) | `PASS V14 compiled race (ctrl+e)`, `(ctrl+o)` and `(refresh during the open's load)` lines; `compiled-v14-race/v14r-gateway.log` (dispatch order: in (1) one `selector=Around` beside the refresh's ordinary `selector=Newest`; in (2) the refresh's ordinary `selector=Newest` before the one `NewestThroughHit ... messages=600`; in (3) the one `NewestThroughHit ... messages=600` before the refresh's ordinary `selector=Newest`); `terminal/v14r-race-served.json` (served pages in commit order); captures `v14r-v14r-open-landed.txt` and `v14r-v14r-settled.txt` |
| Quinn fixture: two terminals with peer-only history and live, held cut and marker-only release, admitted early loss, same-renderer late loss, untrusted peer (draft) | `bun scripts/verification/tui/verify-quinn-fixture.ts --app <abs> --app-sha256 <hex> --proof <abs> --proof-sha256 <hex> --output <new abs dir>` | Five `PASS` lines and `<output>/receipt.json` (`exit: 0`); gateway and peer logs correlated per observation (`fixture-receipts.ts`). Real loopback Quinn; no remote machine. |
| Apparatus self-tests | `bun test scripts/verification/tui` (`fixture-receipts.test.ts`, `mutant-error-oracle.test.ts`) | Harness hygiene only; never product proof. |

Every mode runs under the same signing gate: without `--no-sign` the driver refuses to build without the `974QD84WVC` identity and refuses pre-supplied binaries not signed by that team, before any journey launches. The V7 and V14 rows are draft until the Verifier observes them cold on a declared target. Every V7 and V14 case runs on the compiled signed screen: the zero-prefetch open, the unloaded live change, copy drop on detach, grouped messages, short byte-limited pages, reader cancellation with retry, close with a read held, reload with fresh copy accounting, search supersession and cancellation, around-page context, the 600/601 boundary, the bounded open with OpenCode's timeline jump, the stale-response refusal, the refresh racing ctrl+e and ctrl+o, and the history-eager and offer-every-deep-hit wrong builds forced red. The test-only plugins that drive cancellation, refresh and the wrong builds are written into the run's private temporary directory and loaded with `--extra-plugin`; the shipped binary is unchanged. `apps/agentswitchboard-tui/tests/integration/v7-paging-and-copy.test.ts` and `v14-tui-search.test.ts` remain the composed-screen proofs beneath these journeys.

Planned, not yet present: a driver for `gw/DEL-03` (the link). Add its row, marked draft, in the same change that adds the driver.

## Cleanup

The drivers stop the processes and tmux servers they start (`stopProcess`, `TerminalHarness` cleanup, on its own socket). Confirm afterwards that no `agstui`, `agentstudio-gateway` or `agentstudio-gateway-proof` process from this run remains, by the PIDs recorded in the evidence, never by name. Keep the evidence directory; delete only the binaries you copied into it once the receipt is reported.

## Return

Return the declared target (worktree, branch, commit), each binary's path, SHA-256 and codesign identity, the exact commands with exit codes, each journey's outcome lines, and where its receipt lives. Mark each claim supported, unsupported or unknown, naming harness defects and unreachable routes separately. A driver defect goes to the driver's owner with the command, output and commit; product repairs go to the Implementer. Acceptance remains with the Lead.
