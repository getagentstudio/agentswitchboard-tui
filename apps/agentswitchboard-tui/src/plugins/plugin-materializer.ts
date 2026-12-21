import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

/**
 * Every file the Stage 1 plugin loads, relative to `src/plugins`: its entry and each file it
 * imports by relative path. The one list both this materializer and the compiled build embed.
 */
export const stage1PluginSourceFiles = [
  "../session/generated-wide-ranges.ts",
  "../session/text-width-metrics.ts",
  "../session/portable-sha256-digest.ts",
  "../session/terminal-text-sanitizer.ts",
  "generated-plugin-contract.ts",
  "canonical-projection.ts",
  "search-plugin.ts",
  "switchboard-stage1/plugin-logic.ts",
  "switchboard-stage1/stale-reasons.ts",
  "switchboard-stage1/stale-reload-handler.ts",
  "switchboard-stage1/deferred-command-guards.ts",
  "switchboard-stage1/plugin-wire-guards.ts",
  "switchboard-stage1/interrupt-press-guard.ts",
  "switchboard-stage1/interrupt-key-layer.ts",
  "switchboard-stage1/status-line-format.ts",
  "switchboard-stage1/picker-state.ts",
  "switchboard-stage1/tui.tsx",
] as const;

/**
 * Materialize the real, effect-free Stage 1 OpenCode TUI plugin folder on disk.
 * When compiled via `apps/agentswitchboard-tui/build.ts`, this module is replaced
 * at build time with verbatim embedded source strings so standalone binaries work
 * from any working directory.
 */
export function materializeStage1Plugin(parentDirectory: string): string | undefined {
  const root = join(parentDirectory, "plugins");
  for (const relativePath of stage1PluginSourceFiles) {
    const source = readFileSync(join(import.meta.dirname, relativePath), "utf8");
    const target = join(root, relativePath);
    mkdirSync(dirname(target), { recursive: true, mode: 0o700 });
    writeFileSync(target, source, { mode: 0o600 });
  }
  return join(root, "switchboard-stage1");
}
