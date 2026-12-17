import { join } from "node:path";

/**
 * Specific mutant-plugin failure oracle (F5 / V11):
 * Parses OpenCode's structured `LogSink` tags and asserts:
 * 1. The error belongs to the mutant plugin target/entrypoint (`mutantDir`),
 * 2. It occurred during module load/read (`stage === "read"`), and
 * 3. The error message itself (excluding the imported-from file path) reports a
 *    missing/blocked `effect` package/module resolution.
 *
 * Unrelated setup/cleanup/runtime errors carrying the same mutant path are rejected.
 */
function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isBlockedEffectMutantError(
  event: Record<string, unknown>,
  mutantDir: string,
): boolean {
  if (event.kind !== "tui-error") return false;
  if (typeof event.tags !== "string") return false;
  let parsed: unknown;
  try {
    parsed = JSON.parse(event.tags);
  } catch {
    return false;
  }
  if (!isObjectRecord(parsed)) return false;
  const tags = parsed;
  if (tags.component !== "plugin" || tags.stage !== "read") return false;

  const expectedEntrypoint = `file://${join(mutantDir, "tui.tsx")}`;
  const matchesTarget =
    tags.target === mutantDir ||
    tags.entrypoint === expectedEntrypoint ||
    (typeof tags.entrypoint === "string" && tags.entrypoint.includes(mutantDir));
  if (!matchesTarget) return false;

  if (typeof tags.error !== "string") return false;
  // Strip any `imported from <path>` suffix so the plugin directory name ("mutant-effect-plugin")
  // can NEVER satisfy the package-resolution check on its own!
  const causeWithoutPath = tags.error.replace(/\s+imported from\s+[\s\S]*$/i, "").trim();
  return /^cannot find (?:package|module) ['"]effect['"](?:\s|$)/i.test(causeWithoutPath);
}
