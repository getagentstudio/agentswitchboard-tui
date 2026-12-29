#!/usr/bin/env bun
// Drive Stage 1, gw/DEL-07 paging and search, the P2-2 approval and size bounds and J3, J5, J6
// on the signed native UI. Each scenario has its own fixture gateway, socket and home.
import assert from "node:assert/strict";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { watchedTurnJourneys } from "./watched-turn-journeys.ts";
import { liveClaudeJourneys } from "./live-claude-journeys.ts";
import { clientJourneys } from "./client-journeys.ts";
import { driveScenario } from "./closure-scenario-runner.ts";
import { dailyBoundsScenarios } from "./daily-bounds-journeys.ts";
import { verifyDigest } from "./fixture-terminal.ts";
import {
  exitCodes,
  inBatches,
  verdictOf,
  type Scenario,
  type ScenarioResult,
  type Verdict,
} from "./journey-case-recorder.ts";
import { buildSignedRelay, buildSignedUi, command } from "./launcher-artifacts.ts";
import { chromePath } from "./native-journey-options.ts";
import type { RigContext } from "./native-journey-rig.ts";
import { buildFixtureGateway, pinArtifact } from "./native-tui-harness.ts";
import { pagingSearchScenarios } from "./paging-search-journeys.ts";
import { findDeveloperIdHash } from "./stage1-signing.ts";
import { stage1Scenarios } from "./stage1-journeys.ts";
import { installedWtermVersions } from "./wterm-terminal-core.ts";

const groups: Readonly<Record<string, readonly Scenario[]>> = {
  client: clientJourneys,
  "live-claude": liveClaudeJourneys,
  "watched-turn": watchedTurnJourneys,
  stage1: stage1Scenarios,
  paging: pagingSearchScenarios,
  daily: dailyBoundsScenarios,
};
const allScenarios = Object.values(groups).flat();
const atOnce = 4;

const usage = `Usage: bun run scripts/verification/tui/verify-stage1-and-paging-wterm.ts --out <new-absolute-dir>
       [--only <${Object.keys(groups).join("|")}|scenario>]...

Drives ${allScenarios.length} scenarios, ${atOnce} at a time, and writes receipt.json and captures/.
Exits 0 for PASS, 1 for FAIL (an observation could not be made) and 2 for FINDINGS (the product
was observed and differs from an adopted outcome). Needs macOS, Chrome (or CHROME_BIN), Bun,
@wterm 0.6.1, Rust, mbx or cargo gc, a Developer ID Application identity for team 974QD84WVC and
OPENTUI_LIB_DIR. The UI cannot reach the macOS pasteboard.

Scenarios: ${allScenarios.map(({ name }) => name).join(", ")}`;

export function selectScenarios(only: readonly string[]): readonly Scenario[] {
  if (!only.length) return allScenarios;
  const chosen = only.flatMap((name) => {
    const group = groups[name] ?? allScenarios.filter((scenario) => scenario.name === name);
    assert(group.length, `unknown --only ${name}`);
    return group;
  });
  return allScenarios.filter((scenario) => chosen.includes(scenario));
}

/** Product files must match HEAD, or the commit in the receipt is false. */
export function assertProductClean(): void {
  const product = ["crates", "ui-rs", "vendors", "Cargo.toml", "Cargo.lock"];
  const changed = command("git", ["status", "--porcelain", "--", ...product]).stdout.trim();
  assert.equal(changed, "", "product files differ from HEAD");
}

function printResults(results: readonly ScenarioResult[], errors: readonly string[]): void {
  for (const { name, cases, errors: own } of results) {
    for (const { id, result, observed } of cases)
      console.log(`${result.padEnd(7)} ${id}${observed ? ` — ${observed.slice(0, 200)}` : ""}`);
    for (const error of own) console.log(`FAIL    ${name} — ${error.slice(0, 300)}`);
  }
  for (const error of errors) console.log(`FAIL    ${error}`);
}

async function drive(root: string, only: readonly string[]): Promise<Verdict> {
  const scenarios = selectScenarios(only);
  assertProductClean();
  const sourceHead = command("git", ["rev-parse", "HEAD"]).stdout.trim();
  const chrome = chromePath({
    kind: "run",
    out: root,
    mode: "grids",
    idleSeconds: 0,
    screenshots: "required",
  });
  assert(chrome, "Chrome required");
  const identity = findDeveloperIdHash();
  assert(identity, "Developer ID Application 974QD84WVC required");
  const artifacts = {
    ui: pinArtifact(buildSignedUi(root, identity)),
    relay: pinArtifact(buildSignedRelay(root, identity)),
    gateway: buildFixtureGateway(root, identity),
  };
  const context: RigContext = { root, sourceHead, chrome, artifacts };
  const errors: string[] = [];
  const driven = await inBatches(scenarios, atOnce, (scenario) => driveScenario(context, scenario));
  const captures = await inBatches(driven, atOnce, async ({ result, render }) => {
    try {
      return await render();
    } catch (error) {
      errors.push(`${result.name} captures: ${String(error)}`);
      return [];
    }
  });
  for (const binary of Object.values(artifacts)) {
    try {
      await verifyDigest(binary);
    } catch (error) {
      errors.push(`${binary.path} ${String(error)}`);
    }
  }
  if (command("git", ["rev-parse", "HEAD"]).stdout.trim() !== sourceHead) errors.push("HEAD changed");
  const results = driven.map(({ result }) => result);
  const verdict = errors.length ? "FAIL" : verdictOf(results);
  const receipt = {
    verdict,
    scope: scenarios.length === allScenarios.length ? "all scenarios" : "subset",
    sourceHead,
    versions: installedWtermVersions(),
    artifacts,
    pasteboard: "denied to the UI",
    results,
    captures: captures.flat(),
    errors,
  };
  writeFileSync(join(root, "receipt.json"), JSON.stringify(receipt, null, 2) + "\n", {
    mode: 0o600,
    flag: "wx",
  });
  printResults(results, errors);
  return verdict;
}

if (import.meta.main) {
  const { values } = parseArgs({
    options: {
      help: { type: "boolean" },
      out: { type: "string" },
      only: { type: "string", multiple: true },
    },
  });
  if (values.help) console.log(usage);
  else {
    const { out } = values;
    assert(out && isAbsolute(out), "provide one absolute --out directory");
    mkdirSync(out, { mode: 0o700 });
    const root = realpathSync(out);
    const verdict = await drive(root, values.only ?? []);
    console.log(`${verdict} Stage 1, paging and daily-use journeys`, root);
    process.exitCode = exitCodes[verdict];
  }
}
