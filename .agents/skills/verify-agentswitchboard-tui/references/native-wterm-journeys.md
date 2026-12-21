# Native `@wterm 0.6.1` 8-journey & 6-grid fixture suite

Status: operable on the isolated local fixture gateway (`--fixture-socket`). Hosted Central `wss://`, live `codex-router` `mint.sock`, and two-Mac Tailnet remain unverified (see [staging-wss-cutover.md](staging-wss-cutover.md)).

## What it proves

Drives the compiled, Developer-ID-signed native Rust `agstui-ui` binary (`ui-rs/crates/agstui-native-ui`) through `fixture-relay` (`crates/agentstudio-gateway/examples/fixture_relay.rs`) against a compiled, signed `agentstudio-gateway` (`--features fixture-gateway`) over one real Bun native PTY (`scripts/verification/tui/wterm-pty-session.ts`) with `@wterm/{core,dom,ghostty} 0.6.1` and zero `tmux`.

Adopted sources of correctness:
- `crates/agentstudio-gateway-contract/contract/` (paging, search, approvals, commands, observation cursors)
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

- `all` (default): runs all 8 journeys with a 50s quiet SSE idle wait and captures 12 `original-wterm-dom-png` screenshots (transcript + `F6` picker at each of the 6 adopted grids) when Chrome is available.
- `core`: startup/picker, approvals + 5-field question (`F7`), 520-message rapid `PageUp`/`PageDown` trim & tail recovery, `Ctrl+F` search jump to `#120` + `Ctrl+L` live-tail reload, composer prompt submit + `SIGUSR1` scripted live assistant SSE delivery, and clean `Ctrl+C` exit.
- `idle`: startup/picker, quiet SSE idle survival (`--idle-seconds`, default `50` in `all`/`idle`; only waits `> 45s` test the idle timeout), post-idle `SIGUSR1` live delivery, and clean `Ctrl+C` exit.
- `grids`: startup/picker, `F6` session switch (`Daily fixture` -> `Second daily session`), same-child resize across all 6 adopted grids (`120×36`, `76×30`, `48×24`, `48×12`, `40×24`, `32×24`) with `original-wterm-dom-png` captures and narrow-grid truncation checks (`<= 48` columns), and clean `Ctrl+C` exit.

## The eight journeys and deciding evidence

1. **Startup & `F6` session picker:** launches signed `agstui-ui` on alternate screen with zero `$HOME/.cache/agentswitchboard-tui` creation; verifies two listed sessions (`> Daily fixture`, `Second daily session`) and enters the 520-message tail (`#519`, `#520`).
2. **Approvals & 5-field question (`F7`):** opens `F7 Review requests`, confirms no unverified `Allow always` action is offered, navigates `1/3 -> 2/3 -> 3/3 -> 2/3 -> 1/3`, resolves both permissions (`a`), completes all 5 question fields (text, number, boolean, single-select, multi-select), confirms `No waiting requests`, dismisses with `Escape`, and verifies the inline dock clears.
3. **Rapid paging & trim recovery:** drives rapid `PageUp` bursts into trimmed history (`Viewing older messages — press Ctrl+L for live tail`) asserting monotonic chronology across settled frames, then rapid `PageDown` bursts back to live tail `#520` with the trim bar gone.
4. **Search jump (`Ctrl+F`) & live-tail reload (`Ctrl+L`):** searches `wterm-needle-beta-77`, opens hit `#120` anchored in the upper half of the viewport, re-opens `Ctrl+F` confirming the trim bar, presses `Ctrl+L` to reload live tail, dismisses with `Escape`, and verifies tail `#520` is restored.
5. **Composer prompt submit & scripted live assistant delivery:** submits `"Verify native wterm prompt roundtrip"`, confirms `fixture-command ... action=autoPrompt receipt=521` in `gateway.log` and prompt visibility with idle tab state, triggers `SIGUSR1`, and verifies `"Scripted live SSE update #521"` renders live.
6. **Quiet SSE idle survival (`> 45s`) & post-idle live SSE:** holds the active stream quiet for `>= 50s` with zero transport/disconnect errors in `gateway.log`, triggers a second `SIGUSR1` batch, and verifies `"Post-idle live SSE update #522"` arrives on the same unbroken observation stream.
7. **Session switch & 6-grid same-child resize:** presses `F6`, switches to `Second daily session`, resizes the same `agstui-ui` PID (`uiPid` unchanged across all 5 kernel resizes) through `120×36`, `76×30`, `48×24`, `48×12`, `40×24`, and `32×24`, verifies `…` truncation at `<= 48` columns, and captures 12 `original-wterm-dom-png` screenshots in `<out>/captures/`.
8. **Clean `Ctrl+C` exit, teardown & binary stability:** sends `Ctrl+C`, verifies exit code `0`, `signal: null`, alternate screen restored (`false`), identical termios flags (`finalFlags == initialFlags`), zero `$HOME/.cache/agentswitchboard-tui`, `survivingPids: 0`, Unix socket removed, `HEAD` unchanged, and identical SHA-256 digests on all 3 signed binaries at start and end.

## Signed release test-drive stager

To stage and qualify the 4 production-feature release binaries (`agentstudio-gateway`, `agentstudio-daemon`, `agstui-ui`, `agstui`) privately without installing or connecting to production:

```sh
bun scripts/tooling/stage-signed-tui-testdrive.ts --out <new-absolute-dir>
bun scripts/tooling/stage-signed-tui-testdrive.ts --verify-only --out <existing-absolute-dir>
```

Builds all four binaries in release order (`--release --locked --no-default-features` for gateway and daemon; `-Wl,-dead_strip_dylibs` + `strip -x` + embedded `AGSTUI_GATEWAY_CDHASH` / `AGSTUI_UI_CDHASH` for `agstui`), signs each under team `974QD84WVC` with `--options runtime,hard,kill --timestamp=none` and empty entitlements `{}`, verifies Apple system-only dynamic libraries and launcher size `<= 1.5 MiB`, actively probes `agentstudio-gateway --fixture-socket` refusal in isolation, and writes `<out>/testdrive-receipt.json`. `--verify-only` re-verifies every staged binary against `<out>/testdrive-receipt.json` without rebuilding or re-signing.

## Explicit boundaries

- `verify-native-wterm-journeys.ts` exercises the isolated local fixture gateway (`--fixture-socket`, `--approvals-fixture`, `--daily-use-fixture`) and `fixture-relay` only; it does not test hosted Central `wss://`, live `codex-router` `mint.sock`, two-Mac Tailnet, or pre-signal assistant acknowledgement (`drive_fixture` records only the user prompt while `SIGUSR1` drives assistant replies).
- `stage-signed-tui-testdrive.ts` executes only the isolated `--fixture-socket` refusal probe; launching the staged `agstui` against live Central/Router belongs to the owner's manual test-drive or the `draft` hosted staging cutover recipe in [staging-wss-cutover.md](staging-wss-cutover.md).
