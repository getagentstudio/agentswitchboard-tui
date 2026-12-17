/**
 * The decisions of the link driver (gw/DEL-03, gw/DEL-04, gw/DEL-05 and gw/DEL-08), kept
 * apart from its process calls so they can be tested: which journey each test
 * proves, what nextest reported for each test, which adopted V15 and PQ-V3
 * cases passed, which seeds the campaigns ran, and whether a binary carries
 * the debug Developer ID signature.
 */

import { type RequiredCase, requiredCaseOutcomes, requiredCaseProblems } from "./introduction-required-cases.ts";

export const developerIdTeam = "974QD84WVC";

export type JourneyId = "V5" | "V6" | "V8" | "V9" | "V13" | "V15" | "V16" | "supporting";

/** What each journey proves, from the crates' test suites. */
export const journeyScope: Readonly<Record<JourneyId, string>> = {
  V5: "pure codec and machines (link-wire, link-core): unit tests and Hegel campaigns with required reach, no socket",
  V6: "real GatewayLink and DaemonLink on a Turmoil simulated network, the gateway queue and floor-refusal delivery",
  V8: "stock tokio-quiche 0.23.0 with BBR v2 on loopback UDP: socket boundaries, shaped path, signed peer processes",
  V9: "session switching offer order on the slowed path (gw/DEL-04, R10, D14): new session and live text ahead of old page, quick and late switches, background fetch, rank-once wrong build",
  V13: "deliberate wrong builds on real sockets, each failing its owning oracle while the product build passes",
  V15: "introduction on loopback UDP in one process: ML-DSA-65 pin and CertificateVerify, workspace tickets, admission and release; injected feed, Router and clock",
  V16: "command calls and stage pieces on stock tokio-quiche over loopback UDP (gw/DEL-05, M4, R42-R44, R49-R50): inline round trip, staged pieces, urgent-slot priority, retired call slot release, and lost-connection no-resend",
  supporting: "link-quiche unit tests (transport settings receipt, output queue, link clock)",
};

export const requiredJourneys: readonly JourneyId[] = ["V5", "V6", "V8", "V9", "V13", "V15", "V16"];

/** The e2e modules that hold V15's tests; a test in any other `v15_` module is not placed. */
export const v15TestModules: readonly string[] = [
  "v15_introduction_core",
  "v15_negative_controls",
  "v15_release_barriers",
  "v15_release_interleaving",
  "v15_replacement_refresh",
];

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
      if (testName.startsWith("v9_")) return "V9";
      if (testName.startsWith("v13_")) return "V13";
      if (v15TestModules.includes(testName.split("::")[0] ?? "")) return "V15";
      if (testName.split("::")[0] === "v16_command_streams") return "V16";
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

/** Every kind of problem a run can find, each failing it closed. */
export interface RunProblems {
  /** Expected executables missing at either snapshot, or not all inspected. */
  readonly census: readonly string[];
  readonly signatures: readonly string[];
  readonly target: readonly string[];
  readonly digests: readonly string[];
  readonly journeys: readonly string[];
}

/**
 * The run's verdict from every problem found: an incomplete census of the
 * expected executables, unsigned binaries, a target that was dirty or
 * moved, executables that drifted, and failed or missing tests. Any one
 * fails it closed.
 */
export function runVerdict(problems: RunProblems): RunVerdict {
  const fenced =
    problems.census.length +
      problems.signatures.length +
      problems.target.length +
      problems.digests.length ===
    0;
  const passed = fenced && problems.journeys.length === 0;
  return { exit: passed ? 0 : 1, qualifiedSigned: fenced, printPass: passed };
}

/**
 * The census of the executables the run launches: there must be some, each
 * must exist at the start and at the end, and each must have been
 * inspected. Equality of two incomplete snapshots proves nothing.
 */
export function censusProblems(
  expected: readonly string[],
  before: ReadonlyMap<string, string>,
  after: ReadonlyMap<string, string>,
  inspected: number,
): readonly string[] {
  const problems: string[] = [];
  if (expected.length === 0) problems.push("the listing named no executable to inspect");
  for (const path of expected) {
    if (!before.has(path)) problems.push(`${path}: missing at the start of the run`);
    if (!after.has(path)) problems.push(`${path}: missing at the end of the run`);
  }
  if (inspected !== expected.length) {
    problems.push(`inspected ${inspected} of ${expected.length} expected executables`);
  }
  return problems;
}

/** Everything one finished run is decided from. */
export interface RunEvidence {
  readonly listing: unknown;
  readonly log: string;
  readonly nextestExit: number | null;
  readonly start: TargetState;
  readonly end: TargetState;
  /** Every executable the run launches: the suites and the peer programs. */
  readonly expected: readonly string[];
  /** Each expected executable's fenced identity at the start and the end; absent when missing. */
  readonly before: ReadonlyMap<string, string>;
  readonly after: ReadonlyMap<string, string>;
  /** The signature problems of the executables inspected, and how many were. */
  readonly signatureProblems: readonly string[];
  readonly inspected: number;
  readonly requestedSeeds: { readonly hegel?: string; readonly turmoil?: string };
  /** The adopted cases each named by the tests that prove them. */
  readonly requiredCases: readonly RequiredCase[];
}

/** The decision the driver writes and prints for one finished run. */
export interface RunDecision {
  readonly verdict: RunVerdict;
  readonly problems: readonly string[];
  readonly tallies: Record<JourneyId, JourneyTally>;
  readonly hegelSeed?: string;
  readonly turmoilSeed?: string;
  /** The journeys' outcome lines, empty unless the run passed. */
  readonly outcomes: readonly string[];
  /** One line per required case, empty unless the run passed. */
  readonly cases: readonly string[];
  readonly supporting: string;
  /** Tests passed across the required journeys, zero unless the run passed. */
  readonly passed: number;
}

/** Decides one finished run from its evidence: the driver's whole verdict. */
export function qualifyRun(evidence: RunEvidence): RunDecision {
  const listed = listedTests(evidence.listing);
  const statuses = reportedStatuses(evidence.log);
  const { tallies, problems: tallyProblems } = tallyJourneys(listed, statuses);
  const caseProblems = requiredCaseProblems(
    evidence.requiredCases,
    new Set(listed.map(({ binaryId, testName }) => `${binaryId} ${testName}`)),
    statuses,
  );
  const hegel = campaignSeed(seedsPrinted(evidence.log, "hegel seed"), evidence.requestedSeeds.hegel, "Hegel");
  const turmoil = campaignSeed(
    seedsPrinted(evidence.log, "turmoil rng_seed"),
    evidence.requestedSeeds.turmoil,
    "Turmoil",
  );
  const problems: RunProblems = {
    census: censusProblems(evidence.expected, evidence.before, evidence.after, evidence.inspected),
    signatures: evidence.signatureProblems,
    target: targetProblems(evidence.start, evidence.end),
    digests: digestDrift(evidence.before, evidence.after),
    journeys: [
      ...(evidence.nextestExit === 0 ? [] : [`nextest exited ${evidence.nextestExit}`]),
      ...tallyProblems,
      ...caseProblems,
      ...[hegel.problem, turmoil.problem].filter((problem): problem is string => problem !== undefined),
    ],
  };
  const verdict = runVerdict(problems);
  const outcomes = requiredJourneys.map(
    (journey) => `${journey}: ${tallies[journey].passed}/${tallies[journey].tests} tests passed — ${journeyScope[journey]}`,
  );
  return {
    verdict,
    problems: [...problems.census, ...problems.signatures, ...problems.target, ...problems.digests, ...problems.journeys],
    tallies,
    hegelSeed: hegel.seed,
    turmoilSeed: turmoil.seed,
    outcomes: verdict.printPass ? outcomes : [],
    cases: verdict.printPass ? requiredCaseOutcomes(evidence.requiredCases) : [],
    supporting: `supporting: ${tallies.supporting.passed}/${tallies.supporting.tests} — ${journeyScope.supporting}`,
    passed: verdict.printPass ? requiredJourneys.reduce((sum, journey) => sum + tallies[journey].passed, 0) : 0,
  };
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
