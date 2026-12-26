#!/usr/bin/env bun
/**
 * Cold verification driver for the link, gw/DEL-03 and gw/DEL-08: runs the
 * V5, V6, V8, V13 and V15 journeys as the signed link test suites, places
 * every listed test in its journey, requires a lone PASS for each and for
 * every test each adopted V15 and PQ-V3 case names, checks that every
 * launched binary is signed by Developer ID team 974QD84WVC, fences the
 * declared target (a clean tree whose HEAD and executables do not change
 * from the run's start to its end), and writes a receipt.
 */
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdirSync, openSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { introductionRequiredCases } from "./introduction-required-cases.ts";
import {
  developerIdTeam,
  isU64,
  qualifyRun,
  signatureProblem,
  suiteBinaries,
  targetProblems,
  type TargetState,
} from "./link-journey-results.ts";
import { linkSuiteCommands } from "./link-suite-commands.ts";

const usage = [
  "Usage: bun scripts/verification/link/verify-gw-del03-link.ts --output <evidence dir>",
  "  [--hegel-seed <u64>] [--turmoil-seed <u64>]",
  "Runs gw/DEL-03's V5 (codec and machines, Hegel), V6 (Turmoil link), V8 (stock tokio-quiche sockets)",
  "and V13 (wrong builds), and gw/DEL-08's V15 (introduction) with every adopted V15 and PQ-V3 case,",
  "through the workspace signing runner and writes <output>/receipt.json.",
  "Every expected executable (each listed test binary, link-daemon-peer, link-gateway-peer) must exist",
  "at the run's start and end and be signed by Developer ID 974QD84WVC. The target is fenced: tracked",
  "changes at either end, a HEAD that moves, a test binary whose SHA-512 changes, or a peer program",
  "whose code-directory hash changes (the runner re-signs the peers at each launch) fails the run.",
  "There is no unsigned mode: --no-sign is refused, because an unsigned run is not product proof.",
].join("\n");

const repoRoot = join(import.meta.dirname, "../../..");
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

async function sha512File(path: string): Promise<string> {
  const hash = new Bun.CryptoHasher("sha512");
  for await (const chunk of Bun.file(path).stream()) hash.update(chunk);
  return hash.digest("hex");
}

/** The code-directory hash: the code and its identifier, not the signature's time. */
function cdhash(path: string): string {
  const shown = spawnSync("codesign", ["-d", "--verbose=4", path], { encoding: "utf8" });
  return /^CDHash=([0-9a-f]+)$/m.exec(`${shown.stdout}${shown.stderr}`)?.[1] ?? "unsigned";
}

/**
 * The identity each executable is fenced by: its SHA-512, except the peer
 * programs, which cargo copies up again and the signing runner re-signs at
 * every launch (a new signing time, so new bytes, from the same code): those
 * are fenced by their code-directory hash. A missing executable has no entry,
 * which the census turns into a failure.
 */
async function fencedIdentities(paths: readonly string[], peers: ReadonlySet<string>): Promise<Map<string, string>> {
  const present = paths.filter((path) => existsSync(path));
  const identity = async (path: string): Promise<string> =>
    peers.has(path) ? `cdhash:${cdhash(path)}` : `sha512:${await sha512File(path)}`;
  return new Map(await Promise.all(present.map(async (path) => [path, await identity(path)] as const)));
}

/** The JSON object a Cargo command printed; `cargo gc` may add a line of its own around it. */
function parseListing(stdout: string): unknown {
  return JSON.parse(stdout.slice(stdout.indexOf("{"), stdout.lastIndexOf("}") + 1));
}

interface BinaryRecord {
  readonly path: string;
  readonly sha512: string;
  readonly codesignDetails: string;
  readonly problem?: string;
}

function inspectSignature(path: string, sha512: string): BinaryRecord {
  const verify = spawnSync("codesign", ["--verify", "--strict", path], { encoding: "utf8" });
  const shown = spawnSync("codesign", ["-dv", path], { encoding: "utf8" });
  const codesignDetails = `${shown.stdout}${shown.stderr}`.trim();
  const problem = signatureProblem(path, codesignDetails, verify.status);
  return { path, sha512, codesignDetails, ...(problem ? { problem } : {}) };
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
  const commands = linkSuiteCommands(output);
  const start = targetState();
  const base = { teamIdentifier: developerIdTeam, start, commands: [commands.build, commands.list, commands.run].map((words) => words.join(" ")), logs };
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
    const answer = ([program = "cargo", ...args]: readonly string[]): unknown =>
      parseListing(run(program, args, env));
    const save = (path: string, value: unknown): void =>
      writeFileSync(path, JSON.stringify(value), { mode: 0o600 });
    save(commands.cargoMetadata, answer(commands.metadata));
    save(commands.binaries, answer(commands.build));
    const listing = answer(commands.list);
    writeFileSync(logs.list, `${JSON.stringify(listing, null, 2)}\n`, { mode: 0o600 });
    const targetDirectory = (listing as { "rust-build-meta": { "target-directory": string } })[
      "rust-build-meta"
    ]["target-directory"];
    const peers = new Set(peerBinaries.map((name) => join(targetDirectory, "debug", name)));
    const launched = [...suiteBinaries(listing), ...peers];
    // Listing ran every test binary through the signing runner, and the run can't compile: it launches these builds.
    const before = await fencedIdentities(launched, peers);

    const runLog = openSync(logs.run, "w", 0o600);
    try {
      const [program = "cargo", ...args] = commands.run;
      const ran = spawnSync(program, args, { cwd: repoRoot, env, stdio: ["ignore", runLog, runLog] });
      nextestExit = ran.status;
    } finally {
      closeSync(runLog);
    }
    const after = await fencedIdentities(launched, peers);
    const end = targetState();
    // Every expected executable present at the end is inspected; the census
    // fails the run for any that is not.
    const binaries = await Promise.all(
      launched
        .filter((path) => existsSync(path))
        .map(async (path) => ({ ...inspectSignature(path, await sha512File(path)), fencedBy: after.get(path) })),
    );
    const decision = qualifyRun({
      listing,
      log: readFileSync(logs.run, "utf8"),
      nextestExit,
      start,
      end,
      expected: launched,
      before,
      after,
      signatureProblems: binaries.flatMap((binary) => (binary.problem ? [binary.problem] : [])),
      inspected: binaries.length,
      requestedSeeds: seeds,
      requiredCases: introductionRequiredCases,
    });
    const { verdict } = decision;
    writeReceipt(output, {
      qualifiedSigned: verdict.qualifiedSigned,
      ...base,
      head: start.head,
      end,
      hegelSeed: decision.hegelSeed ?? null,
      turmoilSeed: decision.turmoilSeed ?? null,
      exit: verdict.exit,
      nextestExit,
      passed: decision.passed,
      outcomes: decision.outcomes,
      cases: decision.cases,
      requiredCases: introductionRequiredCases,
      supporting: decision.supporting,
      journeys: decision.tallies,
      expectedExecutables: launched.length,
      problems: decision.problems,
      binaries,
    });
    console.log(`SEEDS hegel=${decision.hegelSeed ?? "?"} turmoil=${decision.turmoilSeed ?? "?"}`);
    for (const binary of binaries) console.log(`BINARY ${binary.path} sha512=${binary.sha512} ${binary.problem ?? "signed 974QD84WVC"}`);
    for (const problem of decision.problems) console.log(`FAIL ${problem}`);
    if (verdict.printPass) {
      for (const outcome of [...decision.outcomes, ...decision.cases, decision.supporting]) {
        console.log(`PASS ${outcome}`);
      }
    }
    console.log(`RECEIPT ${join(output, "receipt.json")} exit=${verdict.exit} qualifiedSigned=${verdict.qualifiedSigned}`);
    return verdict.exit;
  } catch (error) {
    return fail([error instanceof Error ? error.message : String(error)]);
  }
}

if (import.meta.main) {
  process.exitCode = await main();
}
