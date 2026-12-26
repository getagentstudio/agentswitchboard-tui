#!/usr/bin/env bun
// Measure the signed UI's session switching, paging and live text over the real link to another
// Mac, against the same chain on this Mac. It measures and checks telemetry. It never decides
// R41, whose bar needs far more pairs and the UI's store time.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { availableParallelism, loadavg } from "node:os";
import { isAbsolute, join } from "node:path";
import { parseArgs } from "node:util";
import { verifyDigest } from "./fixture-terminal.ts";
import { command } from "./launcher-artifacts.ts";
import { checkedDaemonStats, checkedGatewayStats, checkedQuicConfig } from "./link-telemetry-lines.ts";
import { chromePath } from "./native-journey-options.ts";
import { renderPending } from "./native-journey-rig.ts";
import { addedTime, summarizeBlocks, summarizePairs, type TimedPair } from "./paired-sample-stats.ts";
import type { ActionBreakdown } from "./relay-timing-log.ts";
import { findDeveloperIdHash } from "./stage1-signing.ts";
import { buildTwoMacArtifacts } from "./two-mac-artifacts.ts";
import { startHere, startOver, type FarHost, type FarSide } from "./two-mac-far-side.ts";
import { runBlock, type BlockResult, type PathSamples } from "./two-mac-switch-timing.ts";
import { assertProductClean } from "./verify-stage1-and-paging-wterm.ts";
import { installedWtermVersions } from "./wterm-terminal-core.ts";

const usage = `Usage: bun run scripts/verification/tui/verify-two-mac-screen-switching.ts --out <new-absolute-dir>
       (--far-ssh <host> --far-address <IPv4> | --smoke)
       [--blocks <n>] [--pairs-per-block <n>] [--smoke] [--allow-busy]

Default: 3 blocks of 100 pairs. --smoke runs one block of 4 pairs to check the apparatus, and
without a far Mac it uses a second far side on this Mac. A timing run refuses to start on a busy
Mac. --allow-busy measures anyway and marks the receipt. Exits 0 for MEASURED and 1 for FAIL.
The far Mac needs ssh without a prompt. It gets one private directory, removed at the end.`;

export interface TwoMacOptions {
  readonly out: string;
  readonly far?: FarHost;
  readonly smoke: boolean;
  readonly allowBusy: boolean;
  readonly blocks: number;
  readonly pairsPerBlock: number;
}

export function parseTwoMacArgs(args: readonly string[]): TwoMacOptions | "help" {
  const { values } = parseArgs({
    args: [...args],
    options: {
      help: { type: "boolean" },
      out: { type: "string" },
      "far-ssh": { type: "string" },
      "far-address": { type: "string" },
      blocks: { type: "string" },
      "pairs-per-block": { type: "string" },
      smoke: { type: "boolean" },
      "allow-busy": { type: "boolean" },
    },
  });
  if (values.help) return "help";
  const { out, smoke = false } = values;
  assert(out && isAbsolute(out), "provide one absolute --out directory");
  const count = (text: string | undefined, otherwise: number, most: number): number => {
    const value = Number(text ?? otherwise);
    assert(Number.isSafeInteger(value) && value >= 1 && value <= most, `expected 1 to ${most}`);
    return value;
  };
  const ssh = values["far-ssh"];
  const address = values["far-address"];
  assert(!ssh === !address, "--far-ssh and --far-address go together");
  assert(ssh || smoke, "a timing run needs --far-ssh and --far-address");
  assert(!smoke || (!values.blocks && !values["pairs-per-block"]), "--smoke sets its own size");
  return {
    out,
    ...(ssh && address ? { far: { ssh, address } } : {}),
    smoke,
    allowBusy: values["allow-busy"] ?? false,
    blocks: smoke ? 1 : count(values.blocks, 3, 40),
    // A block of 200 pairs already takes most of a ticket's five minutes.
    pairsPerBlock: smoke ? 4 : count(values["pairs-per-block"], 100, 200),
  };
}

interface HostLoad {
  readonly loadPerCore: number;
  readonly compilers: number;
  readonly quiet: boolean;
}

const quietLoadPerCore = 0.5;
const smokePagePairs = 24;

export function hostLoad(): HostLoad {
  const loadPerCore = Math.round(((loadavg()[0] ?? 0) / availableParallelism()) * 100) / 100;
  const { stdout } = spawnSync("pgrep", ["-x", "rustc|clang|swift-frontend|ld"], { encoding: "utf8" });
  const compilers = stdout.split("\n").filter(Boolean).length;
  return { loadPerCore, compilers, quiet: loadPerCore <= quietLoadPerCore && compilers === 0 };
}

/** Placeholder bars from D19, as added time. They are printed beside the result, not enforced. */
const placeholderBarsMs = {
  switches: { p90: 25, p99: 50 },
  olderPages: { p90: 50, p99: 100 },
  savedText: { p90: 25, p99: 50 },
} as const;

const breakdownNames = [
  "keyToRequestMs",
  "requestToFirstByteMs",
  "firstByteToLastByteMs",
  "lastByteToDrawnMs",
] as const satisfies readonly (keyof ActionBreakdown)[];

function summarizeBreakdown(blocks: readonly PathSamples[]) {
  const parts = blocks.map(({ switches }) => switches.flatMap((entry) => entry.parts ?? []));
  const switches = blocks.flatMap((block) => block.switches).length;
  const measured = parts.flat().length;
  if (!measured) return { switches, withoutBreakdown: switches };
  const summary = Object.fromEntries(
    breakdownNames.map((name) => {
      const { p50, p90, p99 } = summarizeBlocks(parts.map((part) => part.map((one) => one[name])));
      return [name, { p50, p90, p99 }];
    }),
  );
  return { switches, withoutBreakdown: switches - measured, ...summary };
}

const measurements = {
  switches: ({ switches }) => switches,
  firstOpens: ({ opens }) => opens,
  pageUp: ({ pageUp }) => pageUp,
  pageDown: ({ pageDown }) => pageDown,
  olderPages: ({ olderPages }) => olderPages,
  savedText: ({ savedText }) => savedText,
  unsavedTextToFd3: ({ unsavedTextToFd3 }) => unsavedTextToFd3,
} satisfies Record<string, (block: BlockResult) => readonly TimedPair[]>;

/** A measurement with no completed pair says nothing, so it fails the run. */
export function unmeasured(blocks: readonly BlockResult[]): readonly string[] {
  return Object.entries(measurements).flatMap(([name, read]) =>
    blocks.flatMap(read).some((pair) => Number.isFinite(addedTime(pair)))
      ? []
      : [`${name}: no pair completed on both paths`],
  );
}

/** A switch without its FD 3 times means the relay's log and the frames did not line up. */
export function missingBreakdowns(blocks: readonly BlockResult[]): readonly string[] {
  return (["local", "remote"] as const).flatMap((side) => {
    const switches = blocks.flatMap((block) => block[side].switches);
    const missing = switches.filter(({ parts }) => !parts).length;
    return switches.length && !missing
      ? []
      : [`${side} switches: ${missing} of ${switches.length} have no FD 3 breakdown`];
  });
}

/** Everything that keeps the finished blocks from being a complete measurement. */
export function measurementProblems(blocks: readonly BlockResult[], planned: number): readonly string[] {
  const unfinished = blocks.length === planned ? [] : [`${blocks.length} of ${planned} blocks finished`];
  return [...unfinished, ...unmeasured(blocks), ...missingBreakdowns(blocks)];
}

function summarize(blocks: readonly BlockResult[]) {
  const summaries = Object.entries(measurements).flatMap(([name, read]) => {
    const pairs = blocks.flatMap(read);
    return pairs.length ? [[name, summarizePairs(pairs)] as const] : [];
  });
  return {
    pairs: Object.fromEntries(summaries),
    fd3Breakdown: {
      local: summarizeBreakdown(blocks.map(({ local }) => local)),
      remote: summarizeBreakdown(blocks.map(({ remote }) => remote)),
    },
  };
}

function checkTelemetry(side: PathSamples) {
  const { liveGatewayStats, finalGatewayStats, liveDaemonStats, clock } = side;
  assert(liveGatewayStats && finalGatewayStats && liveDaemonStats, "telemetry line missing");
  return {
    liveGateway: checkedGatewayStats(liveGatewayStats),
    finalGateway: checkedGatewayStats(finalGatewayStats),
    liveDaemon: checkedDaemonStats(liveDaemonStats),
    clock,
  };
}

function saveJson(path: string, value: unknown): void {
  writeFileSync(path, JSON.stringify(value, null, 2) + "\n", { mode: 0o600, flag: "wx" });
}

async function measure(options: TwoMacOptions, root: string): Promise<"MEASURED" | "FAIL"> {
  const { far, smoke, allowBusy, blocks, pairsPerBlock } = options;
  assertProductClean();
  const sourceHead = command("git", ["rev-parse", "HEAD"]).stdout.trim();
  const drawing = { kind: "run", out: root, mode: "grids", idleSeconds: 0, screenshots: "required" } as const;
  const chrome = chromePath(drawing);
  assert(chrome, "Chrome required");
  const identity = findDeveloperIdHash();
  assert(identity, "Developer ID Application 974QD84WVC required");
  const binaries = join(root, "bin");
  const artifacts = buildTwoMacArtifacts(binaries, identity);
  const loadBefore = hostLoad();
  assert(
    loadBefore.quiet || allowBusy || smoke,
    `this Mac is busy (${loadBefore.loadPerCore} load per core, ${loadBefore.compilers} compilers)`,
  );
  const results: BlockResult[] = [];
  const errors: string[] = [];
  const telemetry: Record<string, unknown> = {};
  const sides: FarSide[] = [];
  try {
    const here = startHere(binaries);
    sides.push(here);
    const there = far ? await startOver(far, artifacts) : startHere(binaries);
    sides.push(there);
    const [hereReady, thereReady] = await Promise.all([here.start(), there.start()]);
    telemetry.quicConfig = {
      local: checkedQuicConfig(hereReady.quicConfig),
      remote: checkedQuicConfig(thereReady.quicConfig),
    };
    for (let block = 0; block < blocks; block++) {
      const result = await runBlock({
        block,
        pairs: pairsPerBlock,
        // A smoke must still page far enough to ask for an older page.
        pagePairs: smoke ? smokePagePairs : pairsPerBlock,
        textPairs: smoke ? pairsPerBlock : Math.ceil(pairsPerBlock / 4),
        artifacts,
        root,
        here,
        there,
      });
      results.push(result);
      telemetry[`block${block}`] = {
        local: checkTelemetry(result.local),
        remote: checkTelemetry(result.remote),
      };
      console.log(`block ${block + 1}/${blocks} done in ${Math.round(result.milliseconds / 1000)} s`);
    }
  } catch (error) {
    errors.push(String(error).slice(0, 1500));
  }
  for (const [index, side] of sides.entries()) {
    try {
      const line = await side.quit();
      if (results.length) telemetry[index ? "finalRemoteDaemon" : "finalLocalDaemon"] = checkedDaemonStats(line);
    } catch (error) {
      errors.push(`${side.label}: ${String(error).slice(0, 500)}`);
    }
  }
  const loadAfter = hostLoad();
  const captures: string[] = [];
  try {
    const pending = results.flatMap((result) => result.captures);
    captures.push(...(await renderPending({ root, sourceHead, chrome, ui: artifacts.ui }, pending)));
    for (const binary of Object.values(artifacts)) await verifyDigest(binary);
    assert.equal(command("git", ["rev-parse", "HEAD"]).stdout.trim(), sourceHead, "HEAD changed");
  } catch (error) {
    errors.push(String(error).slice(0, 500));
  }
  errors.push(...measurementProblems(results, blocks));
  const verdict = errors.length ? "FAIL" : "MEASURED";
  saveJson(join(root, "samples.json"), results.map(({ captures: _captures, ...samples }) => samples));
  saveJson(join(root, "receipt.json"), {
    verdict,
    kind: smoke ? "apparatus smoke, not a timing result" : "paired timing sample",
    farSide: far ? "another Mac over the link" : "a second far side on this Mac",
    limits: [
      "Times end at the drawn frame, an upper bound on the UI's store time.",
      `${blocks * pairsPerBlock} pairs describe this run. They don't close R41's bar.`,
      "The far Router is scripted and Central's session list is a stand-in.",
      "Peaks are the largest over connections, and control_reserve repeats a setting.",
      "Text times cross two clocks. Each block's clock error is in telemetry.",
      "Unsaved text is timed to FD 3 only: the far runner never opens its item, so the UI has no row to draw it in.",
    ],
    sourceHead,
    versions: installedWtermVersions(),
    artifacts,
    blocks,
    pairsPerBlock,
    blockMilliseconds: results.map(({ milliseconds }) => milliseconds),
    load: { before: loadBefore, after: loadAfter, quiet: loadBefore.quiet && loadAfter.quiet },
    results: results.length ? summarize(results) : null,
    placeholderBarsMs,
    telemetry,
    captures,
    errors,
  });
  if (results.length) printSummary(summarize(results));
  for (const error of errors) console.error(`FAIL ${error}`);
  return verdict;
}

function printSummary(summary: ReturnType<typeof summarize>): void {
  for (const [name, { local, remote, added }] of Object.entries(summary.pairs)) {
    console.log(
      `${name.padEnd(16)} n=${added.samples} failed=${added.failed} p50 local ${local.p50.value} ` +
        `far ${remote.p50.value} | added ms p50 ${added.p50.value} p90 ${added.p90.value} ` +
        `p99 ${added.p99.value} [${added.p99.low}, ${added.p99.high}]`,
    );
  }
}

if (import.meta.main) {
  const options = parseTwoMacArgs(process.argv.slice(2));
  if (options === "help") console.log(usage);
  else {
    mkdirSync(options.out, { mode: 0o700 });
    const root = realpathSync(options.out);
    const verdict = await measure(options, root);
    console.log(`${verdict} two-Mac screen switching${options.smoke ? " (smoke)" : ""}`, root);
    process.exitCode = verdict === "MEASURED" ? 0 : 1;
  }
}
