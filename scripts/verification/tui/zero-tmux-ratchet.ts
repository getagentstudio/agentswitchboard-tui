import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

export interface TmuxViolation {
  readonly relativePath: string;
  readonly line: number;
  readonly text: string;
}

const excludedDirectories = new Set(["vendors", "node_modules", "tmp", "target"]);
const ratchetFiles = new Set([
  "scripts/verification/tui/zero-tmux-ratchet.ts",
  "scripts/verification/tui/zero-tmux-ratchet.test.ts",
]);

export function findForbiddenTmuxMatches(
  relativePath: string,
  content: string,
): readonly TmuxViolation[] {
  if (ratchetFiles.has(relativePath)) return [];
  const product = /^(apps|packages|crates)\//.test(relativePath);
  const violations: TmuxViolation[] = [];
  for (const [index, text] of content.split(/\r?\n/).entries()) {
    if (!/tmux/i.test(text)) continue;
    const remaining = product
      ? text.replace(
          /\b(?:process\.env\.TMUX\b|env::var(?:_os)?\("TMUX"\)|TMUX\b(?=.*passthrough))/g,
          "",
        )
      : text;
    if (/tmux/i.test(remaining)) violations.push({ relativePath, line: index + 1, text });
  }
  return violations;
}

export function scanRepositoryForTmux(repoRoot: string): readonly TmuxViolation[] {
  const violations: TmuxViolation[] = [];
  function visitDirectory(directory: string): void {
    for (const entry of readdirSync(join(repoRoot, directory), { withFileTypes: true })) {
      const relativePath = join(directory, entry.name);
      if (entry.isDirectory()) {
        if (!excludedDirectories.has(entry.name)) visitDirectory(relativePath);
      } else if (entry.isFile() && !ratchetFiles.has(relativePath)) {
        const content = readFileSync(join(repoRoot, relativePath), "utf8");
        violations.push(...findForbiddenTmuxMatches(relativePath, content));
      }
    }
  }
  for (const directory of ["scripts", "packages", "apps", "crates", ".github"])
    visitDirectory(directory);
  return violations;
}
