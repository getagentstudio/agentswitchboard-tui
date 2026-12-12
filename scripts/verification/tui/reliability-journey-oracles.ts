import { isAbsolute } from "node:path";
import { parseArgs } from "node:util";
import type { AppTrace, Executable } from "./fixture-terminal.ts";

function check(ok: boolean, reason: string): asserts ok {
  if (!ok) throw new Error(reason);
}

function supplied(name: string, path?: string, sha256?: string): Executable | undefined {
  if (path === undefined && sha256 === undefined) return undefined;
  check(!!path && isAbsolute(path) && !!sha256 && /^[a-f0-9]{64}$/i.test(sha256),
    "--" + name + " requires an absolute path and matching SHA-256 flag");
  return { path, sha256: sha256.toLowerCase() };
}

export function parseReliabilityArgs(argv: string[]) {
  const string = { type: "string" } as const;
  const { values } = parseArgs({ args: argv, strict: true, allowPositionals: false, options: {
    mode: string, app: string, "app-sha256": string, gateway: string, "gateway-sha256": string,
    output: string, "j6-attaches": string, "live-socket": string, session: string,
    "endpoint-service-id": string, "endpoint-id": string, "no-sign": { type: "boolean" }, help: { type: "boolean" },
  } });
  const mode = values.mode ?? "all";
  check(mode === "all" || mode === "j3" || mode === "j5" || mode === "j6", "Invalid --mode");
  const count = values["j6-attaches"] ?? "11";
  check(/^[1-9]\d*$/.test(count) && Number.isSafeInteger(Number(count)), "Invalid --j6-attaches");
  check(values.output === undefined || isAbsolute(values.output), "--output must be absolute");
  const socket = values["live-socket"];
  const session = values.session;
  const service = values["endpoint-service-id"];
  const endpoint = values["endpoint-id"];
  let live;
  if ([socket, session, service, endpoint].some(value => value !== undefined)) {
    check(!!socket && isAbsolute(socket) && !!session && !!service && !!endpoint &&
      (mode === "j6" || mode === "all"), "J6 needs absolute --live-socket, --session, --endpoint-service-id and --endpoint-id");
    live = { socket, session, service, endpoint };
  }
  return {
    mode, output: values.output, attaches: Number(count), live,
    noSign: values["no-sign"] ?? false, help: values.help ?? false,
    app: supplied("app", values.app, values["app-sha256"]),
    gateway: supplied("gateway", values.gateway, values["gateway-sha256"]),
  } as const;
}

export type ReliabilityOptions = ReturnType<typeof parseReliabilityArgs>;

export function matchedAnswer(event: AppTrace): boolean {
  return event.kind === "witness-answer" && event.matched === true && event.accepted === true;
}

export function terminalEvidence(events: readonly AppTrace[], exitCode: number) {
  // A rejected digest can emit both a stale notification and the corresponding answer.
  const mismatches = events.filter(event => event.kind === "witness-mismatch" ||
    event.reason === "witness-mismatch").length;
  const negativeAnswers = events.filter(event => event.kind === "witness-answer" && event.matched === false).length;
  return {
    exitCode,
    profileClosed: events.some(event => event.kind === "profile-closed"),
    tuiErrors: events.filter(event => event.kind === "tui-error"),
    matchedWitnessAnswers: events.filter(matchedAnswer).length,
    frozenAnswers: events.filter(event => event.kind === "witness-answer" && event.positionFrozen !== false).length,
    witnessMismatchCount: Math.max(mismatches, negativeAnswers),
  };
}

interface TerminalEvidence {
  readonly frozenAnswers: number;
  readonly exitCode: number;
  readonly profileClosed: boolean;
  readonly tuiErrors: readonly unknown[];
  readonly matchedWitnessAnswers: number;
  readonly witnessMismatchCount: number;
}

function verifyTerminal(input: TerminalEvidence, label: string, minimum = 1): void {
  check(input.exitCode === 0, label + "exitCode must be zero");
  check(input.profileClosed === true, label + "profileClosed missing");
  check(input.tuiErrors.length === 0, label + "tuiErrors present");
  check(input.witnessMismatchCount === 0, label + "witnessMismatchCount must be zero");
  check(input.frozenAnswers === 0, label + "frozenAnswers must be zero");
  check(input.matchedWitnessAnswers >= minimum, label + "matchedWitnessAnswers below " + minimum);
}

export function verifyJ3QueuedWitness(input: TerminalEvidence & {
  readonly confirmedPositions: readonly string[];
  readonly expectedFinalPosition: string;
  readonly queuedBannerSeenWhileBusy: boolean;
  readonly queuedBannerClearedOnSettle: boolean;
  readonly busyMarkerIndex: number;
  readonly queuedMarkerIndex: number;
}): void {
  verifyTerminal(input, "J3 ", 2);
  let previous = 0n;
  for (const position of input.confirmedPositions) {
    check(/^\d+$/.test(position) && BigInt(position) >= previous, "J3 confirmedPositions invalid or regressed");
    previous = BigInt(position);
  }
  check(input.confirmedPositions.at(-1) === input.expectedFinalPosition, "J3 confirmedPositions ended early");
  check(input.queuedBannerSeenWhileBusy === true, "J3 queuedBannerSeenWhileBusy missing");
  check(input.queuedBannerClearedOnSettle === true, "J3 queuedBannerClearedOnSettle missing");
  check(input.busyMarkerIndex >= 0, "J3 busyMarkerIndex missing");
  check(input.queuedMarkerIndex > input.busyMarkerIndex, "J3 queuedMarkerIndex missing or out of order");
}

export function verifyJ5IsolatedApprovals(input: TerminalEvidence & {
  readonly savedDecisions: number;
  readonly gatewaySavedDecisions: number;
  readonly approvalPromptVisible: boolean;
  readonly questionPromptVisible: boolean;
  readonly overlaysClearedOnSettle: boolean;
}): void {
  verifyTerminal(input, "J5 ");
  check(input.savedDecisions === 3, "J5 savedDecisions must equal three");
  check(input.gatewaySavedDecisions >= 3, "J5 gatewaySavedDecisions missing");
  check(input.approvalPromptVisible === true, "J5 approvalPromptVisible missing");
  check(input.questionPromptVisible === true, "J5 questionPromptVisible missing");
  check(input.overlaysClearedOnSettle === true, "J5 overlaysClearedOnSettle missing");
}

export function verifyJ6MultiAttachStress(input: {
  readonly requestedAttaches: number;
  readonly cycles: readonly TerminalEvidence[];
  readonly gatewayObserveCloses?: number;
}): void {
  check(Number.isSafeInteger(input.requestedAttaches) && input.requestedAttaches >= 1, "J6 requestedAttaches invalid");
  check(input.cycles.length === input.requestedAttaches, "J6 cycles incomplete");
  for (const [index, cycle] of input.cycles.entries()) verifyTerminal(cycle, "J6 cycle " + (index + 1) + " ");
  check(input.gatewayObserveCloses === undefined || input.gatewayObserveCloses >= input.requestedAttaches,
    "J6 gatewayObserveCloses below attach count");
}
