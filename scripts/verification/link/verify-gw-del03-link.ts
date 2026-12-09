#!/usr/bin/env bun
/**
 * Cold verification driver for gw/DEL-03, the link: runs the V5, V6, V8 and
 * V13 journeys as the signed link test suites, places every listed test in
 * its journey, requires a lone PASS for each, checks that every launched
 * binary is signed by Developer ID team 974QD84WVC, and writes a receipt.
 */
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import {
  campaignSeed,
  developerIdTeam,
  isU64,
  journeyScope,
  listedTests,
  reportedStatuses,
  requiredJourneys,
  seedsPrinted,
  signatureProblem,
  suiteBinaries,
  tallyJourneys,
} from "./link-journey-results.ts";

const usage = [
  "Usage: bun scripts/verification/link/verify-gw-del03-link.ts --output <evidence dir>",
  "  [--hegel-seed <u64>] [--turmoil-seed <u64>]",
  "Runs gw/DEL-03's V5 (codec and machines, Hegel), V6 (Turmoil link), V8 (stock tokio-quiche sockets)",
  "and V13 (wrong builds) through the workspace signing runner and writes <output>/receipt.json.",
  "Every launched test binary must be signed by Developer ID 974QD84WVC. There is no unsigned mode:",
  "--no-sign is refused, because an unsigned run is not product proof on a developer Mac.",
].join("\n");

const repoRoot = join(import.meta.dirname, "../../..");
const linkPackages = ["-p", "agentstudio-link-wire", "-p", "agentstudio-link-core", "-p", "agentstudio-link-quiche"];
const suiteArguments = [...linkPackages, "--features", "test-support"];
/** The V8 peer processes `v8_signed_peers` launches directly from the profile directory. */
const peerBinaries = ["link-daemon-peer", "link-gateway-peer"];

function run(command: string, args: readonly string[], env?: NodeJS.ProcessEnv): string {
  const result = spawnSync(command, args, { cwd: repoRoot, encoding: "utf8", env, maxBuffer: 1 << 28 });
  if (result.status !== 0) throw new Error(`${command} ${args.join(" ")} exited ${result.status}: ${result.stderr}`);
  return result.stdout;
}

async function sha256File(path: string): Promise<string> {
  const hash = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(path).stream()) hash.update(chunk);
  return hash.digest("hex");
}

/** The listing's JSON object; `cargo gc` may add a line of its own around it. */
function parseListing(stdout: string): unknown {
  return JSON.parse(stdout.slice(stdout.indexOf("{"), stdout.lastIndexOf("}") + 1));
}

interface BinaryRecord {
  readonly path: string;
  readonly sha256: string;
  readonly codesignDetails: string;
  readonly problem?: string;
}

async function inspectSignature(path: string): Promise<BinaryRecord> {
  const verify = spawnSync("codesign", ["--verify", "--strict", path], { encoding: "utf8" });
  const shown = spawnSync("codesign", ["-dv", path], { encoding: "utf8" });
  const codesignDetails = `${shown.stdout}${shown.stderr}`.trim();
  const problem = signatureProblem(path, codesignDetails, verify.status);
  return { path, sha256: await sha256File(path), codesignDetails, ...(problem ? { problem } : {}) };
}

function writeReceipt(output: string, receipt: Record<string, unknown>): void {
  writeFileSync(join(output, "receipt.json"), `${JSON.stringify(receipt, null, 2)}\n`, { mode: 0o600 });
}

async function main(): Promise<number> {
  const { values } = parseArgs({
    options: {
      output: { type: "string" },
      "hegel-seed": { type: "string" },
      "turmoil-seed": { type: "string" },
      "no-sign": { type: "boolean" },
      help: { type: "boolean" },
    },
  });
  if (values.help) {
    console.log(usage);
    return 0;
  }
  if (values["no-sign"]) {
    console.error(`REFUSED --no-sign: this driver has no unsigned mode.\n${usage}`);
    return 2;
  }
  if (process.platform !== "darwin") {
    console.error("REFUSED: the signed link journeys need macOS codesign and the 974QD84WVC Developer ID.");
    return 2;
  }
  if (!values.output) {
    console.error(`--output is required.\n${usage}`);
    return 2;
  }
  for (const flag of ["hegel-seed", "turmoil-seed"] as const) {
    const seed = values[flag];
    if (seed !== undefined && !isU64(seed)) {
      console.error(`--${flag} must be a decimal u64, got ${seed}`);
      return 2;
    }
  }
  const output = resolve(values.output);
  mkdirSync(output, { recursive: true, mode: 0o700 });
  if (existsSync(join(output, "receipt.json"))) {
    console.error(`${output} already holds a receipt; give a new evidence directory.`);
    return 2;
  }

  const head = run("git", ["rev-parse", "HEAD"]).trim();
  const trackedChanges = run("git", ["status", "--porcelain", "--untracked-files=no"]).trim();
  const env: NodeJS.ProcessEnv = { ...process.env };
  if (values["hegel-seed"]) env.HEGEL_SEED = values["hegel-seed"];
  if (values["turmoil-seed"]) env.LINK_TURMOIL_SEED = values["turmoil-seed"];
  const logs = { list: join(output, "nextest-list.json"), run: join(output, "nextest-run.log") };
  const runCommand = ["cargo", "gc", "nextest", "run", ...suiteArguments, "--no-fail-fast", "--no-tests", "fail"];
  const problems: string[] = [];
  let nextestExit: number | null = null;
  const base = { head, trackedClean: trackedChanges === "", command: runCommand.join(" "), logs };

  try {
    console.log(`TARGET ${head}${trackedChanges ? " (tracked changes present: not pinned to head)" : ""}`);
    const listing = parseListing(
      run("cargo", ["gc", "nextest", "list", ...suiteArguments, "--message-format", "json"], env),
    );
    writeFileSync(logs.list, `${JSON.stringify(listing, null, 2)}\n`, { mode: 0o600 });

    const runLog = openSync(logs.run, "w", 0o600);
    try {
      const ran = spawnSync(
        runCommand[0] ?? "cargo",
        [...runCommand.slice(1), "--color", "never", "--success-output", "final"],
        { cwd: repoRoot, env, stdio: ["ignore", runLog, runLog] },
      );
      nextestExit = ran.status;
    } finally {
      closeSync(runLog);
    }
    if (nextestExit !== 0) problems.push(`nextest exited ${nextestExit}`);
    const log = readFileSync(logs.run, "utf8");

    const { tallies, problems: tallyProblems } = tallyJourneys(listedTests(listing), reportedStatuses(log));
    problems.push(...tallyProblems);
    const hegel = campaignSeed(seedsPrinted(log, "hegel seed"), values["hegel-seed"], "Hegel");
    const turmoil = campaignSeed(seedsPrinted(log, "turmoil rng_seed"), values["turmoil-seed"], "Turmoil");
    for (const seed of [hegel, turmoil]) if (seed.problem) problems.push(seed.problem);

    const targetDirectory = (listing as { "rust-build-meta": { "target-directory": string } })[
      "rust-build-meta"
    ]["target-directory"];
    const launched = [
      ...suiteBinaries(listing),
      ...peerBinaries.map((name) => join(targetDirectory, "debug", name)),
    ];
    const binaries = await Promise.all(launched.map(inspectSignature));
    for (const binary of binaries) if (binary.problem) problems.push(binary.problem);

    const outcomes = requiredJourneys.map(
      (journey) => `${journey}: ${tallies[journey].passed}/${tallies[journey].tests} tests passed — ${journeyScope[journey]}`,
    );
    const supporting = `supporting: ${tallies.supporting.passed}/${tallies.supporting.tests} — ${journeyScope.supporting}`;
    const passed = requiredJourneys.reduce((sum, journey) => sum + tallies[journey].passed, 0);
    const exit = problems.length === 0 ? 0 : 1;
    writeReceipt(output, {
      qualifiedSigned: binaries.every((binary) => binary.problem === undefined),
      teamIdentifier: developerIdTeam,
      ...base,
      hegelSeed: hegel.seed ?? null,
      turmoilSeed: turmoil.seed ?? null,
      exit,
      nextestExit,
      passed,
      outcomes,
      supporting,
      journeys: tallies,
      problems,
      binaries,
    });
    console.log(`SEEDS hegel=${hegel.seed ?? "?"} turmoil=${turmoil.seed ?? "?"}`);
    for (const binary of binaries) console.log(`BINARY ${binary.path} sha256=${binary.sha256} ${binary.problem ?? "signed 974QD84WVC"}`);
    for (const problem of problems) console.log(`FAIL ${problem}`);
    if (exit === 0) for (const outcome of [...outcomes, supporting]) console.log(`PASS ${outcome}`);
    console.log(`RECEIPT ${join(output, "receipt.json")} exit=${exit}`);
    return exit;
  } catch (error) {
    problems.push(error instanceof Error ? error.message : String(error));
    writeReceipt(output, { qualifiedSigned: false, ...base, exit: 1, nextestExit, passed: 0, problems });
    for (const problem of problems) console.log(`FAIL ${problem}`);
    return 1;
  }
}

if (import.meta.main) {
  process.exitCode = await main();
}
