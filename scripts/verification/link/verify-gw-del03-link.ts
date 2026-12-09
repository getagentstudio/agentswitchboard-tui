#!/usr/bin/env bun
/**
 * Cold verification driver for gw/DEL-03, the link: runs the V5, V6, V8 and
 * V13 journeys as the signed link test suites, places every listed test in
 * its journey, requires a lone PASS for each, checks that every launched
 * binary is signed by Developer ID team 974QD84WVC, fences the declared
 * target (a clean tree whose HEAD and executables do not change from the
 * run's start to its end), and writes a receipt.
 */
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import {
  campaignSeed,
  developerIdTeam,
  digestDrift,
  isU64,
  journeyScope,
  listedTests,
  reportedStatuses,
  requiredJourneys,
  runVerdict,
  seedsPrinted,
  signatureProblem,
  suiteBinaries,
  tallyJourneys,
  targetProblems,
  type TargetState,
} from "./link-journey-results.ts";

const usage = [
  "Usage: bun scripts/verification/link/verify-gw-del03-link.ts --output <evidence dir>",
  "  [--hegel-seed <u64>] [--turmoil-seed <u64>]",
  "Runs gw/DEL-03's V5 (codec and machines, Hegel), V6 (Turmoil link), V8 (stock tokio-quiche sockets)",
  "and V13 (wrong builds) through the workspace signing runner and writes <output>/receipt.json.",
  "Every launched test binary must be signed by Developer ID 974QD84WVC. The target is fenced: a tree",
  "with tracked changes, a HEAD that moves or an executable whose SHA-256 changes fails the run.",
  "There is no unsigned mode: --no-sign is refused, because an unsigned run is not product proof.",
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

function targetState(): TargetState {
  return {
    head: run("git", ["rev-parse", "HEAD"]).trim(),
    trackedClean: run("git", ["status", "--porcelain", "--untracked-files=no"]).trim() === "",
  };
}

async function sha256File(path: string): Promise<string> {
  const hash = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(path).stream()) hash.update(chunk);
  return hash.digest("hex");
}

/** The code-directory hash: the code and its identifier, not the signature's time. */
function cdhash(path: string): string {
  const shown = spawnSync("codesign", ["-d", "--verbose=4", path], { encoding: "utf8" });
  return /^CDHash=([0-9a-f]+)$/m.exec(`${shown.stdout}${shown.stderr}`)?.[1] ?? "unsigned";
}

/**
 * The identity each executable is fenced by: its SHA-256, except the peer
 * programs, which cargo copies up again and the signing runner re-signs at
 * every launch (a new signing time, so new bytes, from the same code): those
 * are fenced by their code-directory hash.
 */
async function fencedIdentities(paths: readonly string[], peers: ReadonlySet<string>): Promise<Map<string, string>> {
  const present = paths.filter((path) => existsSync(path));
  const identity = async (path: string): Promise<string> =>
    peers.has(path) ? `cdhash:${cdhash(path)}` : `sha256:${await sha256File(path)}`;
  return new Map(await Promise.all(present.map(async (path) => [path, await identity(path)] as const)));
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

function inspectSignature(path: string, sha256: string): BinaryRecord {
  const verify = spawnSync("codesign", ["--verify", "--strict", path], { encoding: "utf8" });
  const shown = spawnSync("codesign", ["-dv", path], { encoding: "utf8" });
  const codesignDetails = `${shown.stdout}${shown.stderr}`.trim();
  const problem = signatureProblem(path, codesignDetails, verify.status);
  return { path, sha256, codesignDetails, ...(problem ? { problem } : {}) };
}

function writeReceipt(output: string, receipt: Record<string, unknown>): void {
  writeFileSync(join(output, "receipt.json"), `${JSON.stringify(receipt, null, 2)}\n`, { mode: 0o600 });
}

/** Parses and checks the arguments; a refusal is the exit code to return. */
function parseArguments(): { readonly output: string; readonly seeds: Record<string, string | undefined> } | number {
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
  const refusal = values["no-sign"]
    ? "REFUSED --no-sign: this driver has no unsigned mode."
    : process.platform !== "darwin"
      ? "REFUSED: the signed link journeys need macOS codesign and the 974QD84WVC Developer ID."
      : !values.output
        ? "--output is required."
        : [values["hegel-seed"], values["turmoil-seed"]].some((seed) => seed !== undefined && !isU64(seed))
          ? "--hegel-seed and --turmoil-seed must be decimal u64 values."
          : undefined;
  if (refusal !== undefined || !values.output) {
    console.error(`${refusal}\n${usage}`);
    return 2;
  }
  return { output: resolve(values.output), seeds: { hegel: values["hegel-seed"], turmoil: values["turmoil-seed"] } };
}

async function main(): Promise<number> {
  const parsed = parseArguments();
  if (typeof parsed === "number") return parsed;
  const { output, seeds } = parsed;
  mkdirSync(output, { recursive: true, mode: 0o700 });
  if (existsSync(join(output, "receipt.json"))) {
    console.error(`${output} already holds a receipt; give a new evidence directory.`);
    return 2;
  }
  const env: NodeJS.ProcessEnv = { ...process.env };
  if (seeds.hegel) env.HEGEL_SEED = seeds.hegel;
  if (seeds.turmoil) env.LINK_TURMOIL_SEED = seeds.turmoil;
  const logs = { list: join(output, "nextest-list.json"), run: join(output, "nextest-run.log") };
  const runCommand = ["cargo", "gc", "nextest", "run", ...suiteArguments, "--no-fail-fast", "--no-tests", "fail"];
  const start = targetState();
  const base = { teamIdentifier: developerIdTeam, start, command: runCommand.join(" "), logs };
  let nextestExit: number | null = null;
  const fail = (problems: readonly string[], end?: TargetState): number => {
    writeReceipt(output, { qualifiedSigned: false, ...base, head: start.head, end, exit: 1, nextestExit, passed: 0, problems });
    for (const problem of problems) console.log(`FAIL ${problem}`);
    return 1;
  };
  console.log(`TARGET ${start.head}${start.trackedClean ? "" : " (tracked changes present)"}`);
  // A dirty start fails at once: the run could not say which source it observed.
  if (!start.trackedClean) return fail(targetProblems(start, { ...start, trackedClean: true }));

  try {
    const listing = parseListing(
      run("cargo", ["gc", "nextest", "list", ...suiteArguments, "--message-format", "json"], env),
    );
    writeFileSync(logs.list, `${JSON.stringify(listing, null, 2)}\n`, { mode: 0o600 });
    const targetDirectory = (listing as { "rust-build-meta": { "target-directory": string } })[
      "rust-build-meta"
    ]["target-directory"];
    const peers = new Set(peerBinaries.map((name) => join(targetDirectory, "debug", name)));
    const launched = [...suiteBinaries(listing), ...peers];
    // Listing ran every test binary through the signing runner: these are the builds the run launches.
    const before = await fencedIdentities(launched, peers);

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
    const after = await fencedIdentities(launched, peers);
    const end = targetState();
    const log = readFileSync(logs.run, "utf8");

    const { tallies, problems: tallyProblems } = tallyJourneys(listedTests(listing), reportedStatuses(log));
    const hegel = campaignSeed(seedsPrinted(log, "hegel seed"), seeds.hegel, "Hegel");
    const turmoil = campaignSeed(seedsPrinted(log, "turmoil rng_seed"), seeds.turmoil, "Turmoil");
    const journeyProblems = [
      ...(nextestExit === 0 ? [] : [`nextest exited ${nextestExit}`]),
      ...tallyProblems,
      ...[hegel.problem, turmoil.problem].filter((problem): problem is string => problem !== undefined),
    ];
    const binaries = await Promise.all(
      [...after.keys()].map(async (path) => ({
        ...inspectSignature(path, await sha256File(path)),
        fencedBy: after.get(path),
      })),
    );
    const problems = {
      signatures: binaries.flatMap((binary) => (binary.problem ? [binary.problem] : [])),
      target: targetProblems(start, end),
      digests: digestDrift(before, after),
      journeys: journeyProblems,
    };
    const verdict = runVerdict(problems);
    const outcomes = requiredJourneys.map(
      (journey) => `${journey}: ${tallies[journey].passed}/${tallies[journey].tests} tests passed — ${journeyScope[journey]}`,
    );
    const supporting = `supporting: ${tallies.supporting.passed}/${tallies.supporting.tests} — ${journeyScope.supporting}`;
    const allProblems = [...problems.signatures, ...problems.target, ...problems.digests, ...problems.journeys];
    writeReceipt(output, {
      qualifiedSigned: verdict.qualifiedSigned,
      ...base,
      head: start.head,
      end,
      hegelSeed: hegel.seed ?? null,
      turmoilSeed: turmoil.seed ?? null,
      exit: verdict.exit,
      nextestExit,
      passed: verdict.printPass ? requiredJourneys.reduce((sum, journey) => sum + tallies[journey].passed, 0) : 0,
      outcomes: verdict.printPass ? outcomes : [],
      supporting,
      journeys: tallies,
      problems: allProblems,
      binaries,
    });
    console.log(`SEEDS hegel=${hegel.seed ?? "?"} turmoil=${turmoil.seed ?? "?"}`);
    for (const binary of binaries) console.log(`BINARY ${binary.path} sha256=${binary.sha256} ${binary.problem ?? "signed 974QD84WVC"}`);
    for (const problem of allProblems) console.log(`FAIL ${problem}`);
    if (verdict.printPass) for (const outcome of [...outcomes, supporting]) console.log(`PASS ${outcome}`);
    console.log(`RECEIPT ${join(output, "receipt.json")} exit=${verdict.exit} qualifiedSigned=${verdict.qualifiedSigned}`);
    return verdict.exit;
  } catch (error) {
    return fail([error instanceof Error ? error.message : String(error)]);
  }
}

if (import.meta.main) {
  process.exitCode = await main();
}
