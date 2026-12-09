import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const sourceFiles = [
  "generated-plugin-contract.ts",
  "canonical-projection.ts",
  "search-plugin.ts",
  "switchboard-stage1/plugin-logic.ts",
  "switchboard-stage1/tui.tsx",
] as const;

/**
 * Materialize the real, effect-free Stage 1 OpenCode TUI plugin folder on disk.
 * When compiled via `apps/agentswitchboard-tui/build.ts`, this module is replaced
 * at build time with verbatim embedded source strings so standalone binaries work
 * from any working directory.
 */
export function materializeStage1Plugin(parentDirectory: string): string {
  const root = join(parentDirectory, "plugins");
  for (const relativePath of sourceFiles) {
    const source = readFileSync(join(import.meta.dirname, relativePath), "utf8");
    const target = join(root, relativePath);
    mkdirSync(dirname(target), { recursive: true, mode: 0o700 });
    writeFileSync(target, source, { mode: 0o600 });
  }
  return join(root, "switchboard-stage1");
}
