import { expect, test } from "bun:test";
import {
  parseReliabilityArgs, terminalEvidence, verifyJ3QueuedWitness, verifyJ5IsolatedApprovals, verifyJ6MultiAttachStress,
} from "./reliability-journey-oracles.ts";

test("a successful refresh cannot erase the preceding frozen mismatch", () => {
  const answer = { pid: 1, kind: "witness-answer", accepted: true };
  const evidence = terminalEvidence([
    { pid: 1, kind: "witness-stale", reason: "witness-mismatch" },
    { ...answer, matched: false, positionFrozen: true },
    { ...answer, matched: true, positionFrozen: false },
    { pid: 1, kind: "profile-closed" },
  ], 0);
  expect(evidence).toMatchObject({ witnessMismatchCount: 1, frozenAnswers: 1, matchedWitnessAnswers: 1 });
});

test("defaults and explicit live target with pinned binaries", () => {
  expect(parseReliabilityArgs([])).toMatchObject({ mode: "all", attaches: 11, noSign: false });
  const digest = "a".repeat(64);
  expect(parseReliabilityArgs([
    "--mode", "j6", "--live-socket", "/fixture", "--session", "ses_a", "--endpoint-id", "test",
    "--endpoint-service-id", "service", "--j6-attaches", "2", "--app", "/app", "--app-sha256", digest,
    "--gateway", "/gateway", "--gateway-sha256", digest, "--output", "/out", "--no-sign",
  ])).toMatchObject({ mode: "j6", attaches: 2, noSign: true, live: { session: "ses_a" } });
  expect(parseReliabilityArgs(["--help"]).help).toBe(true);
});

for (const args of [
  "--mode other", "--output relative", "--live-socket relative", "--app /app", "--app-sha256 aa",
  "--gateway /gateway", "--gateway-sha256 aa", "--j6-attaches 0", "--j6-attaches -1",
  "--j6-attaches 1.5", "--j6-attaches 999999999999999999", "--live-socket /sock", "--session orphan",
  "--app /app --app-sha256 invalid", "--gateway relative --gateway-sha256 " + "a".repeat(64),
  "--unknown", "positional",
]) {
  test("reject " + args, () => expect(() => parseReliabilityArgs(args.split(" "))).toThrow());
}

const cycle = {
  exitCode: 0, profileClosed: true, tuiErrors: [], matchedWitnessAnswers: 1, witnessMismatchCount: 0, frozenAnswers: 0,
};
const faults = [
  { exitCode: 1 }, { profileClosed: false }, { tuiErrors: ["error"] },
  { matchedWitnessAnswers: 0 }, { witnessMismatchCount: 1 }, { frozenAnswers: 1 },
];
const queued = {
  ...cycle, matchedWitnessAnswers: 2, confirmedPositions: ["9", "20", "65"],
  expectedFinalPosition: "65", queuedBannerSeenWhileBusy: true, queuedBannerClearedOnSettle: true,
  busyMarkerIndex: 1, queuedMarkerIndex: 3,
};
const approvals = {
  ...cycle, savedDecisions: 3, gatewaySavedDecisions: 3, approvalPromptVisible: true,
  questionPromptVisible: true, overlaysClearedOnSettle: true,
};
const stress = { requestedAttaches: 11, cycles: Array.from({ length: 11 }, () => cycle), gatewayObserveCloses: 11 };

test("valid outcomes including external gateway without local log", () => {
  verifyJ3QueuedWitness(queued);
  verifyJ5IsolatedApprovals(approvals);
  verifyJ6MultiAttachStress(stress);
  verifyJ6MultiAttachStress({ requestedAttaches: 1, cycles: [cycle] });
});

for (const fault of [
  ...faults, { matchedWitnessAnswers: 1 },
  { confirmedPositions: ["20", "19", "65"] }, { confirmedPositions: ["20", "60"] },
  { confirmedPositions: [] }, { confirmedPositions: ["invalid", "65"] },
  { queuedBannerSeenWhileBusy: false }, { queuedBannerClearedOnSettle: false },
  { busyMarkerIndex: -1 }, { queuedMarkerIndex: 0 }, { queuedMarkerIndex: 1 },
]) {
  const key = Object.keys(fault)[0]!;
  test("J3 " + JSON.stringify(fault), () =>
    expect(() => verifyJ3QueuedWitness({ ...queued, ...fault })).toThrow(key));
}
for (const fault of [
  ...faults, { savedDecisions: 2 }, { savedDecisions: 4 }, { gatewaySavedDecisions: 2 },
  { approvalPromptVisible: false }, { questionPromptVisible: false }, { overlaysClearedOnSettle: false },
]) {
  test("J5 " + JSON.stringify(fault), () =>
    expect(() => verifyJ5IsolatedApprovals({ ...approvals, ...fault })).toThrow(Object.keys(fault)[0]!));
}
for (const fault of faults) {
  test("J6 last attach " + JSON.stringify(fault), () => {
    const cycles = [...stress.cycles.slice(0, 10), { ...cycle, ...fault }];
    expect(() => verifyJ6MultiAttachStress({ ...stress, cycles })).toThrow("cycle 11 " + Object.keys(fault)[0]);
  });
}
for (const fault of [{ requestedAttaches: 0 }, { cycles: stress.cycles.slice(1) }, { gatewayObserveCloses: 10 }]) {
  test("J6 " + Object.keys(fault)[0], () =>
    expect(() => verifyJ6MultiAttachStress({ ...stress, ...fault })).toThrow(Object.keys(fault)[0]!));
}
