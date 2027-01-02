/* oxlint-disable no-restricted-properties -- T-0368 */
import { appendFileSync } from "node:fs";

import {
  buildNextestExcludeFilter,
  buildNextestIncludeFilter,
  readFlakeQuarantine,
  validateFlakeQuarantine,
} from "./validate-flake-quarantine.ts";

type CiMode = "docs" | "ts_only" | "ui_only" | "cache_warm" | "full";

interface ChangedPath {
  readonly path: string;
  readonly symlink: boolean;
}

export function selectCiMode(
  event: string,
  changes: readonly ChangedPath[],
  options?: { readonly mergeQueueActive?: boolean },
): CiMode {
  if (event === "push" && options?.mergeQueueActive === true) return "cache_warm";
  if (event !== "pull_request" || changes.length === 0) return "full";

  let mode: CiMode = "docs";
  for (const { path, symlink } of changes) {
    const parts = path.split("/");
    if (parts.some((part) => !part || part === "." || part === "..")) return "full";
    if (path.startsWith("ui-rs/")) {
      mode = "ui_only";
      continue;
    }
    if (
      /^(?:AGENTS|REVIEW|VERIFICATION|AUTOMATIONS)\.md$/iu.test(path) ||
      path.startsWith(".agents/skills/") ||
      path.startsWith(".claude/skills/")
    ) {
      if (/\.(?:rs|tsx?|js|json|ya?ml|toml|sh)$/iu.test(path)) return "full";
      if (!symlink && !/\.(?:md|txt)$/iu.test(path)) return "full";
      if (mode === "docs") mode = "ts_only";
      continue;
    }
    if (path.startsWith("docs/")) {
      if (parts.includes(".agents") || parts.includes(".claude")) return "full";
      if (!/\.(?:md|txt|html|svg|png|jpe?g|webp)$/iu.test(path)) return "full";
      continue;
    }
    if (
      path.startsWith("rust-toolchain") ||
      /^(?:CLA|CONTRIBUTING|THIRD_PARTY_NOTICES)\.md$/iu.test(path)
    )
      return "full";
    if (!/^[^/]+\.md$/iu.test(path)) return "full";
  }
  return mode;
}

// With rename detection disabled each raw record has one header and one path.
// A move must account for the removed source even if its destination is a doc.
export function parseGitChanges(raw: string): ChangedPath[] {
  const fields = raw.split("\0");
  if (fields.pop() !== "") return [];
  const changes: ChangedPath[] = [];
  for (let index = 0; index < fields.length; index += 2) {
    const header = fields[index];
    const path = fields[index + 1];
    if (!header || !path) return [];
    const modes = /^:(\d{6}) (\d{6}) [0-9a-f]+ [0-9a-f]+ [ADMT]$/u.exec(header);
    if (!modes) return [];
    const symlink =
      (modes[1] === "120000" && modes[2] === "000000") ||
      (modes[2] === "120000" && (modes[1] === "000000" || modes[1] === "120000"));
    changes.push({ path, symlink });
  }
  return changes;
}

function changedPaths(base = "", head = ""): ChangedPath[] {
  const objectId = /^[0-9a-f]{40}$/u;
  if (!objectId.test(base) || !objectId.test(head)) return [];
  const diff = Bun.spawnSync([
    "git",
    "diff",
    "--raw",
    "-z",
    "--no-renames",
    "--ignore-submodules=none",
    `${base}...${head}`,
    "--",
  ]);
  if (!diff.success) {
    console.warn("Cannot establish the PR diff. Running all checks.");
    return [];
  }
  return parseGitChanges(diff.stdout.toString());
}

export function buildCiPlanOutputs(mode: CiMode, rawQuarantine: unknown, nowMs: number): string[] {
  const entries = mode === "docs" ? [] : validateFlakeQuarantine(rawQuarantine, nowMs);
  const runRootRust = mode === "full" || mode === "cache_warm";
  return [
    `mode=${mode}`,
    `run_rust_checks=${runRootRust}`,
    `run_rust_tests=${runRootRust}`,
    `run_typescript=${mode !== "docs" && mode !== "cache_warm"}`,
    `run_rust_ui=${runRootRust || mode === "ui_only"}`,
    `quarantine_root_exclude=${buildNextestExcludeFilter(entries, "root")}`,
    `quarantine_root_include=${buildNextestIncludeFilter(entries, "root")}`,
    `quarantine_ui_exclude=${buildNextestExcludeFilter(entries, "ui-rs")}`,
    `quarantine_ui_include=${buildNextestIncludeFilter(entries, "ui-rs")}`,
  ];
}

if (import.meta.main) {
  const { CI_EVENT_NAME: event = "", CI_DIFF_BASE, CI_DIFF_HEAD, GITHUB_OUTPUT } = process.env;
  if (!GITHUB_OUTPUT) throw new Error("GITHUB_OUTPUT is required");
  const changes = event === "pull_request" ? changedPaths(CI_DIFF_BASE, CI_DIFF_HEAD) : [];
  const mode = selectCiMode(event, changes, {
    mergeQueueActive: process.env.CI_MERGE_QUEUE_ACTIVE === "true",
  });
  const policy = mode === "docs" ? undefined : readFlakeQuarantine();
  const outputs = buildCiPlanOutputs(mode, policy, Date.now());
  appendFileSync(GITHUB_OUTPUT, `${outputs.join("\n")}\n`);
}
