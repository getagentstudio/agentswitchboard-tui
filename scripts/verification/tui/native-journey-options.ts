import assert from "node:assert/strict";
import { existsSync } from "node:fs";
import type { JourneyOptions } from "./native-tui-harness.ts";
import { ADOPTED_TUI_GRIDS } from "./wterm-terminal-core.ts";

export const usage = `Usage: bun scripts/verification/tui/verify-native-wterm-journeys.ts --out <new-absolute-dir>
       [--mode all|core|idle|grids] [--idle-seconds N] [--screenshots|--no-screenshots]
       bun scripts/verification/tui/verify-native-wterm-journeys.ts --help

Requires macOS, Developer ID Application team 974QD84WVC, Bun, @wterm 0.6.1,
Rust, mbx or cargo gc, the pinned OpenCode checkout and OPENTUI_LIB_DIR.
Uses a signed fixture gateway, fixture relay and native release UI in an isolated home.
No production services. Writes private receipt.json, gateway.log and screen evidence.

All modes check startup, the two-session /sessions picker, entry into 520 messages and Ctrl+C
exit, terminal restoration, tracked PIDs, socket cleanup and binary digest stability.
  core   Resolve two permissions and a five-field question with Review requests before rapid
         PageUp/PageDown trim and restoration, /search hit #120, Reload live tail, prompt
         submission, live delivery, queue changes, interrupt, rename and refusals.
  idle   Quiet SSE survival and a fresh SIGUSR1 delivery after the wait.
  grids  Switch sessions and resize one child across ${ADOPTED_TUI_GRIDS.join(", ")}.
  all    Run the eight base journeys and session actions (default).
Idle defaults to 50 seconds for all/idle and 0 for core/grids. A positive override
adds the wait to quick modes. Only waits over 45 seconds test that timeout.
All/grids capture transcript and /sessions original-wterm-dom-png pairs if Chrome is found.
--screenshots requires Chrome (CHROME_BIN or system Chrome). --no-screenshots keeps text only.`;

export function chromePath(options: JourneyOptions): string | undefined {
  if (options.screenshots === "off") return undefined;
  const chrome = [
    process.env.CHROME_BIN,
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    Bun.which("google-chrome"),
    Bun.which("chromium"),
  ].find((path: string | undefined | null): path is string => Boolean(path && existsSync(path)));
  assert(chrome || options.screenshots !== "required", "Chrome required by --screenshots");
  return chrome;
}
