/**
 * The decisions of the gw/DEL-03 link driver, kept apart from its process
 * calls so they can be tested: which journey each test proves, what nextest
 * reported for each test, which seeds the campaigns ran, and whether a
 * binary carries the debug Developer ID signature.
 */

export const developerIdTeam = "974QD84WVC";

export type JourneyId = "V5" | "V6" | "V8" | "V13" | "supporting";

/** What each journey proves, from the crates' `tests/README.md` files. */
export const journeyScope: Readonly<Record<JourneyId, string>> = {
  V5: "pure codec and machines (link-wire, link-core): unit tests and Hegel campaigns with required reach, no socket",
  V6: "real GatewayLink and DaemonLink on a Turmoil simulated network, the gateway queue and floor-refusal delivery",
  V8: "stock tokio-quiche 0.23.0 with BBR v2 on loopback UDP: socket boundaries, shaped path, signed peer processes",
  V13: "deliberate wrong builds on real sockets, each failing its owning oracle while the product build passes",
  supporting: "link-quiche unit tests (transport settings receipt, output queue)",
};

export const requiredJourneys: readonly JourneyId[] = ["V5", "V6", "V8", "V13"];

/** The journey a test belongs to, or undefined when the driver cannot place it (a failure). */
export function journeyOf(binaryId: string, testName: string): JourneyId | undefined {
  switch (binaryId) {
    case "agentstudio-link-wire":
    case "agentstudio-link-core":
    case "agentstudio-link-core::integration":
      return "V5";
    case "agentstudio-link-quiche::integration":
      return "V6";
    case "agentstudio-link-quiche::e2e":
      if (testName.startsWith("v8_")) return "V8";
      if (testName.startsWith("v13_")) return "V13";
      return undefined;
    case "agentstudio-link-quiche":
      return "supporting";
    default:
      return undefined;
  }
}

export interface ListedTest {
  readonly binaryId: string;
  readonly testName: string;
}

/** Every non-ignored test case in `cargo nextest list --message-format json` output. */
export function listedTests(listJson: unknown): readonly ListedTest[] {
  const suites = (listJson as { "rust-suites"?: Record<string, unknown> })["rust-suites"] ?? {};
  const tests: ListedTest[] = [];
  for (const [binaryId, suite] of Object.entries(suites)) {
    const cases = (suite as { testcases?: Record<string, { ignored?: boolean }> }).testcases ?? {};
    for (const [testName, testCase] of Object.entries(cases)) {
      if (!testCase.ignored) tests.push({ binaryId, testName });
    }
  }
  return tests;
}

/** Every suite's binary path in the same listing: the executables nextest launched. */
export function suiteBinaries(listJson: unknown): readonly string[] {
  const suites = (listJson as { "rust-suites"?: Record<string, unknown> })["rust-suites"] ?? {};
  return Object.values(suites).map((suite) => (suite as { "binary-path": string })["binary-path"]);
}

const statusLine = /^\s*([A-Z]+)\s+\[\s*[\d.]+s\]\s+\(\s*\d+\/\d+\)\s+(\S+)\s+(\S+)\s*$/;

/**
 * Each test's statuses as nextest printed them (`PASS`, `FAIL`, `SIGKILL`, ...).
 * `SLOW` only annotates a test past the slow threshold (nextest also prints
 * it over a slow test's captured output); every test still gets its own
 * terminal status line, so `SLOW` is never taken as a result.
 */
export function reportedStatuses(log: string): ReadonlyMap<string, ReadonlySet<string>> {
  const statuses = new Map<string, Set<string>>();
  for (const line of log.split("\n")) {
    const match = statusLine.exec(line);
    if (!match || match[1] === "SLOW") continue;
    const [, status, binaryId, testName] = match;
    const key = `${binaryId} ${testName}`;
    statuses.set(key, (statuses.get(key) ?? new Set()).add(status ?? ""));
  }
  return statuses;
}

export interface JourneyTally {
  readonly tests: number;
  readonly passed: number;
}

/**
 * Tally every listed test into its journey. A problem is any test the driver
 * cannot place, any listed test without a lone PASS, any reported test that
 * was not listed, and any required journey with no test.
 */
export function tallyJourneys(
  listed: readonly ListedTest[],
  statuses: ReadonlyMap<string, ReadonlySet<string>>,
): { readonly tallies: Record<JourneyId, JourneyTally>; readonly problems: readonly string[] } {
  const tallies = Object.fromEntries(
    Object.keys(journeyScope).map((journey) => [journey, { tests: 0, passed: 0 }]),
  ) as Record<JourneyId, { tests: number; passed: number }>;
  const problems: string[] = [];
  const listedKeys = new Set<string>();
  for (const { binaryId, testName } of listed) {
    const key = `${binaryId} ${testName}`;
    listedKeys.add(key);
    const journey = journeyOf(binaryId, testName);
    if (journey === undefined) {
      problems.push(`no journey for ${key}`);
      continue;
    }
    tallies[journey].tests += 1;
    const seen = [...(statuses.get(key) ?? [])];
    if (seen.length === 1 && seen[0] === "PASS") tallies[journey].passed += 1;
    else problems.push(`${journey} ${key}: ${seen.length === 0 ? "no result" : seen.join(", ")}`);
  }
  for (const key of statuses.keys()) {
    if (!listedKeys.has(key)) problems.push(`reported but not listed: ${key}`);
  }
  for (const journey of requiredJourneys) {
    if (tallies[journey].tests === 0) problems.push(`${journey} ran no test`);
  }
  return { tallies, problems };
}

/** The distinct seeds a log printed for one marker (`hegel seed=`, `turmoil rng_seed=`). */
export function seedsPrinted(log: string, marker: string): readonly string[] {
  const pattern = new RegExp(`${marker}=(\\d+)`, "g");
  return [...new Set([...log.matchAll(pattern)].map((match) => match[1] ?? ""))];
}

/** The one seed every campaign ran, checked against the requested seed when given. */
export function campaignSeed(
  printed: readonly string[],
  requested: string | undefined,
  what: string,
): { readonly seed?: string; readonly problem?: string } {
  if (printed.length !== 1) return { problem: `${what}: expected one seed, printed [${printed.join(", ")}]` };
  const [seed] = printed;
  if (requested !== undefined && seed !== requested) {
    return { problem: `${what}: requested ${requested}, campaigns ran ${seed}` };
  }
  return { seed };
}

/** A seed argument: a decimal u64. */
export function isU64(text: string): boolean {
  return /^\d{1,20}$/.test(text) && BigInt(text) <= 0xffff_ffff_ffff_ffffn;
}

/** The declared target as Git shows it at one moment of the run. */
export interface TargetState {
  readonly head: string;
  readonly trackedClean: boolean;
}

/**
 * Why the run did not observe one declared target: tracked changes at its
 * start or end, or a HEAD that moved between them.
 */
export function targetProblems(start: TargetState, end: TargetState): readonly string[] {
  const problems: string[] = [];
  if (!start.trackedClean) problems.push(`tracked changes at the start of the run (HEAD ${start.head})`);
  if (!end.trackedClean) problems.push(`tracked changes at the end of the run (HEAD ${end.head})`);
  if (start.head !== end.head) problems.push(`HEAD moved during the run: ${start.head} -> ${end.head}`);
  return problems;
}

/**
 * Executables whose fenced identity (a SHA-256, or a code-directory hash for
 * a binary re-signed at each launch) changed between the run's start and
 * its end, or that appeared or vanished: the run cannot say which build it
 * observed.
 */
export function digestDrift(
  before: ReadonlyMap<string, string>,
  after: ReadonlyMap<string, string>,
): readonly string[] {
  const problems: string[] = [];
  for (const [path, digest] of before) {
    const later = after.get(path);
    if (later === undefined) problems.push(`${path}: gone by the end of the run`);
    else if (later !== digest) problems.push(`${path}: changed during the run (${digest} -> ${later})`);
  }
  for (const path of after.keys()) {
    if (!before.has(path)) problems.push(`${path}: not present at the start of the run`);
  }
  return problems;
}

/** What a run may claim: only a run with no problem of any kind passes or counts as signed. */
export interface RunVerdict {
  readonly exit: 0 | 1;
  readonly qualifiedSigned: boolean;
  /** Whether the journeys' `PASS` lines may be printed. */
  readonly printPass: boolean;
}

/**
 * The run's verdict from every problem found: unsigned binaries, a target
 * that was dirty or moved, executables that drifted, and failed or missing
 * tests. Any one fails it closed.
 */
export function runVerdict(problems: {
  readonly signatures: readonly string[];
  readonly target: readonly string[];
  readonly digests: readonly string[];
  readonly journeys: readonly string[];
}): RunVerdict {
  const fenced = problems.signatures.length + problems.target.length + problems.digests.length === 0;
  const passed = fenced && problems.journeys.length === 0;
  return { exit: passed ? 0 : 1, qualifiedSigned: fenced, printPass: passed };
}

/** The identifier the workspace signing runner gives an executable (`dev.shravansunder.test.<name>`). */
export function expectedIdentifier(binaryPath: string): string {
  const name = binaryPath.split("/").at(-1) ?? binaryPath;
  return `dev.shravansunder.test.${name.replace(/-[0-9a-f]{16}$/, "")}`;
}

/** Why a binary's signature does not qualify, or undefined when it does. */
export function signatureProblem(
  binaryPath: string,
  codesignDetails: string,
  strictVerifyExit: number | null,
): string | undefined {
  const team = /^TeamIdentifier=(.+)$/m.exec(codesignDetails)?.[1];
  const identifier = /^Identifier=(.+)$/m.exec(codesignDetails)?.[1];
  if (strictVerifyExit !== 0) return `${binaryPath}: codesign --verify --strict failed`;
  if (/^Signature=adhoc$/m.test(codesignDetails)) return `${binaryPath}: ad-hoc signature`;
  if (team !== developerIdTeam) return `${binaryPath}: team ${team ?? "none"}, not ${developerIdTeam}`;
  const expected = expectedIdentifier(binaryPath);
  if (identifier !== expected) return `${binaryPath}: identifier ${identifier ?? "none"}, expected ${expected}`;
  return undefined;
}
