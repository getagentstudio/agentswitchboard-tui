# Native `@wterm 0.6.1` 11-journey & 6-grid fixture suite

Status: operable on the isolated local fixture gateway (`--fixture-socket`). Hosted Central `wss://`, live `codex-router` `mint.sock`, and two-Mac Tailnet remain unverified (see [staging-wss-cutover.md](staging-wss-cutover.md)).

## What it proves

Drives the compiled, Developer-ID-signed native Rust `agstui-ui` binary (`ui-rs/crates/agstui-native-ui`) through `fixture-relay` (`crates/agentstudio-gateway/examples/fixture_relay.rs`) against a compiled, signed `agentstudio-gateway` (`--features fixture-gateway`) over one real Bun native PTY (`scripts/verification/tui/wterm-pty-session.ts`) with `@wterm/{core,dom,ghostty} 0.6.1` and zero `tmux`.

Adopted sources of correctness:
- `crates/agentstudio-gateway-contract/contract/` (paging, search, approvals, commands, observation cursors)
- `design.ts` Wave 2 ergonomic rules (`R68` 0-idle-chrome / max-1-muted-line surface budget, `R69` own `agstui` config defaults & concise verbosity, `R70` native searchable 2-line `Sessions` picker & `"Jump to latest"` trimmed-tail control, `V24` Gate 0 visual parity and `48×30` compact-pane verification)
- `REVIEW.md` (`TUI-WTERM-01`: six adopted grids, same-child resize, headless Chrome `original-wterm-dom-png` captures, zero `tmux`)
- `AGENTS.md` (empty `{}` entitlements, Developer ID team `974QD84WVC`, isolated temp roots, zero profile writes)

## Prerequisites

- macOS with Developer ID Application signing identity for team `974QD84WVC`
- Bun on `PATH`, Rust toolchain (`mbx` or `cargo gc`), pinned `vendors/opencode` checkout, and `OPENTUI_LIB_DIR` pointing to the staged OpenTUI native library
- Headless Google Chrome (`CHROME_BIN`, `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`, `google-chrome`, or `chromium`) for `original-wterm-dom-png` screenshots (optional unless `--screenshots` is passed)
- A new, nonexistent absolute output directory for `--out`

## Driver and modes

```sh
bun scripts/verification/tui/verify-native-wterm-journeys.ts --out <new-absolute-dir> \
  [--mode all|core|idle|grids] [--idle-seconds N] [--screenshots|--no-screenshots]
```

- `all` (default) runs all 11 checkpoints. It includes a 50s quiet SSE wait by default and captures 12 `original-wterm-dom-png` screenshots (transcript and `F6` picker at each grid) when Chrome is available and captures are enabled.
- `core` runs nine checkpoints by default. It covers startup, approvals, paging, search, prompt delivery, all three M4b-1 session-action journeys and clean exit. A positive `--idle-seconds` adds the idle check.
- `idle`: startup/picker, quiet SSE idle survival (`--idle-seconds`, default `50` in `all`/`idle`; only waits `> 45s` test the idle timeout), post-idle `SIGUSR1` live delivery, and clean `Ctrl+C` exit.
- `grids`: startup/picker, `F6` session switch (`Daily fixture` -> `Second daily session`), same-child resize across all 6 adopted grids (`120×36`, `76×30`, `48×24`, `48×12`, `40×24`, `32×24`) with `original-wterm-dom-png` captures and `selectedPickerRow` width-bound checks down to `32×24`, and clean `Ctrl+C` exit.

## The 11 journeys and deciding evidence

The numbers group eight base journeys and three M4b-1 additions. Check `completed` in `receipt.json` by name. The driver runs the session actions before grid checks and clean exit.

1. **Startup & `Sessions` picker:** launches signed `agstui-ui` on alternate screen with zero `$HOME/.cache/agentswitchboard-tui` creation; verifies the native searchable 2-line `Sessions` picker (`Sessions`, `Search sessions`, `All (2)`/`Waiting`/`Archived` tabs, selected row highlight on `Daily fixture` without a `> ` prefix, plus `Second daily session`) and enters the 520-message tail (`#519`, `#520`) with zero Switchboard idle chrome.
2. **Approvals & 5-field question:** with `--approvals-fixture`, the primary session mounts the inline question form (`How should the release go out?`) and suppresses duplicate `asks:` chrome under `R68` (when no inline form is active, a single muted Switchboard-authored `DEL-11`-fenced `<Agent> asks: approval needed` / `<Agent> asks: input needed` line is shown, with zero untrusted agent title outside F7). Opens the Approvals dialog via `Ctrl+P` `Approvals` (without dismissing the inline question), confirms no unverified `Allow always` action is offered, navigates `1/3 -> 2/3 -> 3/3 -> 2/3 -> 1/3`, resolves both permissions (`a`), completes all 5 question fields (text, number, boolean, single-select, multi-select), confirms `No waiting requests`, dismisses with `Escape`, and verifies the inline dock clears.
3. **Rapid paging & trim recovery:** drives rapid `PageUp` bursts into trimmed history (`Jump to latest`) asserting monotonic chronology across settled frames, then rapid `PageDown` bursts back to live tail `#520` with `"Jump to latest"` gone.
4. **Search jump (`Ctrl+F`) & `"Jump to latest"` reload:** searches `wterm-needle-beta-77`, opens hit `#120` anchored in the upper half of the viewport with `"Jump to latest"` shown, taps `"Jump to latest"` directly on the transcript, and verifies tail `#520` is restored with `"Jump to latest"` cleared.
5. **Composer prompt submit & scripted live assistant delivery:** submits `"Verify native wterm prompt roundtrip"`, confirms `fixture-command ... action=autoPrompt receipt=521` in `gateway.log` and prompt visibility with quiet idle state, triggers `SIGUSR1`, and verifies `"Scripted live SSE update #521"` renders live.
6. **Quiet SSE idle survival (`> 45s`) & post-idle live SSE:** holds the active stream quiet for `>= 50s` with zero transport/disconnect errors in `gateway.log`, triggers a second `SIGUSR1` batch, and verifies `"Post-idle live SSE update #522"` arrives on the same unbroken observation stream.
7. **Session switch & 6-grid same-child resize:** opens `Sessions` (`F6`), switches to `Second daily session`, resizes the same `agstui-ui` PID (`uiPid` unchanged across all 5 kernel resizes) through `120×36`, `76×30`, `48×24`, `48×12`, `40×24`, and `32×24`, verifies `selectedPickerRow` fits cleanly within each grid's column width down to `32×24` without overflow, and captures 12 `original-wterm-dom-png` screenshots in `<out>/captures/`.
8. **Clean `Ctrl+C` exit, teardown & binary stability:** sends `Ctrl+C`, verifies exit code `0`, `signal: null`, alternate screen restored (`false`), identical termios flags (`finalFlags == initialFlags`), zero `$HOME/.cache/agentswitchboard-tui`, `survivingPids: 0`, Unix socket removed, `HEAD` unchanged, and identical SHA-512 digests on all 3 signed binaries at start and end.
9. **Queue send, delete, pull back and simulated restart resume.** Queue `parked` with `Ctrl+X`, then `Enter` (`queuePrompt`), verifying the single muted `1 waiting` line and cleared draft. The fixture uses `SIGUSR1` to simulate a restart pause (`1 waiting · held: the Router was restarted`), then resumes (`resumeQueue`) and sends (`sendQueuedNow`). Queue and delete `discard` (`deleteQueued`), then queue and pull back `recover` (`pullBackQueued`). The queue line clears and `recover` appears exactly once in the composer.
10. **Turn change and focus reset, then double Escape.** Submit the restored draft (confirming OpenCode's `esc interrupt`) and press `Escape` to arm the first turn. A fixture `SIGUSR1` replaces it and shows `Turn changed`. Re-arm, open `Sessions` (`F6`) to reset the gesture and dismiss the picker with `Escape`. Only the next double `Escape` stops the turn. Check `gateway.log` for exactly one `action=interruptTurn` and `fixture-interrupted turn=01900000-0000-7000-8000-000000000099`.
11. **Live title rename, fork refusal and rewind refusal.** Rename the session to `Daily fixture renamed` (`renameSession`) and check the live header and `Sessions` picker row. Fork (`forkSession`) shows the plain-English refusal toast. Press `Ctrl+X`, then `u` (`rewindSession`) for the rewind refusal toast. The journey checks both toasts and gateway actions. The transport test `rewind_always_requests_a_refusal_and_never_changes_history` separately checks that rewind leaves history unchanged.

See `scripts/verification/tui/session-action-journeys.ts` for the three action sequences and `scripts/verification/tui/native-journey-options.ts` for mode coverage.

## Wave 2 (`V24`, `R68`–`R70`) Gate 0 visual parity & `48×30` Rex proof

When verifying Wave 2 surface-budget or picker changes:
- Compare `48×30` and `120×36` captures of signed `agstui-ui` against stock vendored OpenCode (`vendors/opencode`) at the same grids: idle chats must have `0` Switchboard chrome lines above the composer, active states at most `1` muted line, and no retired chrome (`Ready`, `Running`, `Interrupt turn`, `Review requests`, `Chats`, `Search`, `on another Mac`, `Remove files`).
- On a developer Mac with an active Rex workspace, launch signed `agstui-ui` in a `48×30` Rex pane and confirm the 2-line `Sessions` picker, idle composer, and active single-line indicators render cleanly without clipping or leaked escape sequences.

## Signed release test-drive stager

To stage and qualify the 4 production-feature release binaries (`agentstudio-gateway`, `agentstudio-daemon`, `agstui-ui`, `agstui`) privately without installing or connecting to production:

```sh
bun scripts/tooling/stage-signed-tui-testdrive.ts --out <new-absolute-dir>
bun scripts/tooling/stage-signed-tui-testdrive.ts --verify-only --out <existing-absolute-dir>
```

Builds all four binaries in release order (`--release --locked --no-default-features` for gateway and daemon; `-Wl,-dead_strip_dylibs` + `strip -x` for `agstui`, which compiles in no sibling CDHash), signs each under team `974QD84WVC` with `--options runtime,hard,kill --timestamp=none` and empty entitlements `{}`, verifies Apple system-only dynamic libraries and launcher size `<= 1.5 MiB`, actively probes `agentstudio-gateway --fixture-socket` refusal in isolation, and writes `<out>/testdrive-receipt.json`. `--verify-only` re-verifies every staged binary against `<out>/testdrive-receipt.json` without rebuilding or re-signing.

## Explicit boundaries

- `verify-native-wterm-journeys.ts` exercises the isolated local fixture gateway (`--fixture-socket`, `--approvals-fixture`, `--daily-use-fixture`) and `fixture-relay` only; it does not test hosted Central `wss://`, live `codex-router` `mint.sock`, two-Mac Tailnet, or pre-signal assistant acknowledgement (`drive_fixture` records only the user prompt while `SIGUSR1` drives assistant replies).
- `stage-signed-tui-testdrive.ts` executes only the isolated `--fixture-socket` refusal probe; launching the staged `agstui` against live Central/Router belongs to the owner's manual test-drive or the `draft` hosted staging cutover recipe in [staging-wss-cutover.md](staging-wss-cutover.md).
