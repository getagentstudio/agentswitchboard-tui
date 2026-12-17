import { expect, test } from "bun:test";
import {
  campaignSeed,
  censusProblems,
  digestDrift,
  expectedIdentifier,
  isU64,
  journeyOf,
  listedTests,
  qualifyRun,
  reportedStatuses,
  runVerdict,
  seedsPrinted,
  signatureProblem,
  suiteBinaries,
  tallyJourneys,
  targetProblems,
} from "./link-journey-results.ts";
import { introductionRequiredCases, requiredCaseProblems } from "./introduction-required-cases.ts";

const listing = {
  "rust-suites": {
    "agentstudio-link-core::integration": {
      "binary-path": "/t/debug/deps/integration-0123456789abcdef",
      testcases: { "v5_follow::campaign": { ignored: false }, "v5_offer::skipped": { ignored: true } },
    },
    "agentstudio-link-quiche::integration": {
      "binary-path": "/t/debug/deps/integration-fedcba9876543210",
      testcases: { "turmoil_pages::cut": { ignored: false } },
    },
    "agentstudio-link-quiche::e2e": {
      "binary-path": "/t/debug/deps/e2e-0123456789abcdef",
      testcases: {
        "v8_stock_sockets::item": { ignored: false },
        "v9_switching::v9_after_a_switch_the_new_page_goes_ahead_of_every_remaining_byte_of_the_old_one": {
          ignored: false,
        },
        "v13_negative_controls::fence": { ignored: false },
        "v15_introduction_core::proved": { ignored: false },
        "v16_command_streams::inline_call": { ignored: false },
      },
    },
  },
};

const allPassLog = [
  "        PASS [   1.104s] (  1/7) agentstudio-link-core::integration v5_follow::campaign",
  "        SLOW [> 60.000s] (───────) agentstudio-link-quiche::e2e v8_stock_sockets::item",
  "        PASS [  60.487s] (  2/7) agentstudio-link-quiche::e2e v8_stock_sockets::item",
  "        PASS [   0.312s] (  3/7) agentstudio-link-quiche::e2e v9_switching::v9_after_a_switch_the_new_page_goes_ahead_of_every_remaining_byte_of_the_old_one",
  "        PASS [   0.075s] (  4/7) agentstudio-link-quiche::e2e v13_negative_controls::fence",
  "        PASS [   0.081s] (  5/7) agentstudio-link-quiche::integration turmoil_pages::cut",
  "        PASS [   0.203s] (  6/7) agentstudio-link-quiche::e2e v15_introduction_core::proved",
  "        PASS [   0.192s] (  7/7) agentstudio-link-quiche::e2e v16_command_streams::inline_call",
  "     Summary [  61.870s] 7 tests run: 7 passed (1 slow), 0 skipped",
].join("\n");

const v15Case = {
  id: "V15 proved",
  tests: ["agentstudio-link-quiche::e2e v15_introduction_core::proved"],
};

test("each link test binary maps to the journey its tests README names, and an unknown one to none", (): void => {
  expect(journeyOf("agentstudio-link-wire", "wire_frame_encoder::round_trip")).toBe("V5");
  expect(journeyOf("agentstudio-link-core::integration", "v5_follow::x")).toBe("V5");
  expect(journeyOf("agentstudio-link-quiche::integration", "floor_refusal_delivery::x")).toBe("V6");
  expect(journeyOf("agentstudio-link-quiche::e2e", "v8_signed_peers::x")).toBe("V8");
  expect(journeyOf("agentstudio-link-quiche::e2e", "v9_switching::v9_after_a_switch")).toBe("V9");
  expect(journeyOf("agentstudio-link-quiche::e2e", "v13_negative_controls::x")).toBe("V13");
  expect(journeyOf("agentstudio-link-quiche::e2e", "v15_release_barriers::x")).toBe("V15");
  expect(journeyOf("agentstudio-link-quiche::e2e", "v15_harness::x")).toBeUndefined();
  expect(journeyOf("agentstudio-link-quiche::e2e", "v16_command_streams::x")).toBe("V16");
  expect(journeyOf("agentstudio-link-quiche::e2e", "v16_unknown::x")).toBeUndefined();
  expect(journeyOf("agentstudio-link-quiche::e2e", "v16_command_streams_extra::x")).toBeUndefined();
  expect(journeyOf("agentstudio-link-quiche::e2e", "v99_unknown::x")).toBeUndefined();
  expect(journeyOf("agentstudio-link-quiche::e2e", "socket_harness::x")).toBeUndefined();
  expect(journeyOf("agentstudio-gateway", "anything")).toBeUndefined();
});

test("every listed test passing gives each journey its count and no problem; ignored tests are not listed", (): void => {
  const listed = listedTests(listing);
  expect(listed).toHaveLength(7);
  const { tallies, problems } = tallyJourneys(listed, reportedStatuses(allPassLog));
  expect(problems).toEqual([]);
  expect(tallies.V5).toEqual({ tests: 1, passed: 1 });
  expect(tallies.V6).toEqual({ tests: 1, passed: 1 });
  expect(tallies.V8).toEqual({ tests: 1, passed: 1 });
  expect(tallies.V9).toEqual({ tests: 1, passed: 1 });
  expect(tallies.V13).toEqual({ tests: 1, passed: 1 });
  expect(tallies.V15).toEqual({ tests: 1, passed: 1 });
  expect(tallies.V16).toEqual({ tests: 1, passed: 1 });
});

test("a failed, missing, unplaced or unlisted test and an empty journey are each a problem", (): void => {
  const failed = allPassLog.replace("PASS [   0.075s]", "FAIL [   0.075s]");
  expect(tallyJourneys(listedTests(listing), reportedStatuses(failed)).problems).toEqual([
    "V13 agentstudio-link-quiche::e2e v13_negative_controls::fence: FAIL",
  ]);
  const missing = allPassLog.split("\n").filter((line) => !line.includes("turmoil_pages")).join("\n");
  expect(tallyJourneys(listedTests(listing), reportedStatuses(missing)).problems).toEqual([
    "V6 agentstudio-link-quiche::integration turmoil_pages::cut: no result",
  ]);
  const unplaced = [
    { binaryId: "agentstudio-link-quiche::e2e", testName: "socket_harness::helper" },
    { binaryId: "agentstudio-link-quiche::e2e", testName: "v99_unknown::case" },
  ];
  const unplacedProblems = tallyJourneys(unplaced, new Map()).problems;
  expect(unplacedProblems).toContain(
    "no journey for agentstudio-link-quiche::e2e socket_harness::helper",
  );
  expect(unplacedProblems).toContain(
    "no journey for agentstudio-link-quiche::e2e v99_unknown::case",
  );
  const extra = `${allPassLog}\n        PASS [   0.1s] (  7/7) agentstudio-link-wire stray::test`;
  expect(tallyJourneys(listedTests(listing), reportedStatuses(extra)).problems).toEqual([
    "reported but not listed: agentstudio-link-wire stray::test",
  ]);
  expect(tallyJourneys([], new Map()).problems).toEqual([
    "V5 ran no test",
    "V6 ran no test",
    "V8 ran no test",
    "V9 ran no test",
    "V13 ran no test",
    "V15 ran no test",
    "V16 ran no test",
  ]);
});

test("a required case passes only when every test it names was listed and passed alone", (): void => {
  const listedKeys = new Set(
    listedTests(listing).map(({ binaryId, testName }) => `${binaryId} ${testName}`),
  );
  const passing = reportedStatuses(allPassLog);
  expect(requiredCaseProblems([v15Case], listedKeys, passing)).toEqual([]);
  const failed = reportedStatuses(allPassLog.replace("PASS [   0.203s]", "FAIL [   0.203s]"));
  expect(requiredCaseProblems([v15Case], listedKeys, failed)).toEqual([
    "V15 proved: agentstudio-link-quiche::e2e v15_introduction_core::proved FAIL",
  ]);
  const silent = reportedStatuses(allPassLog.split("\n").filter((line) => !line.includes("::proved")).join("\n"));
  expect(requiredCaseProblems([v15Case], listedKeys, silent)).toEqual([
    "V15 proved: agentstudio-link-quiche::e2e v15_introduction_core::proved no result",
  ]);
  const absent = { id: "V15 absent", tests: ["agentstudio-link-quiche::e2e v15_negative_controls::gone"] };
  expect(requiredCaseProblems([absent], listedKeys, passing)).toEqual([
    "V15 absent: agentstudio-link-quiche::e2e v15_negative_controls::gone not listed",
  ]);
  expect(requiredCaseProblems([{ id: "V15 empty", tests: [] }], listedKeys, passing)).toEqual([
    "V15 empty: names no test",
  ]);
});

test("every adopted V15 and PQ-V3 case names tests the driver places in a journey", (): void => {
  const ids = introductionRequiredCases.map((requiredCase) => requiredCase.id);
  expect(ids.filter((id) => id.startsWith("V15 "))).toHaveLength(12);
  expect(ids.filter((id) => id.startsWith("PQ-"))).toHaveLength(3);
  expect(new Set(ids).size).toBe(ids.length);
  for (const requiredCase of introductionRequiredCases) {
    expect(requiredCase.tests.length).toBeGreaterThan(0);
    for (const key of requiredCase.tests) {
      const [binaryId = "", testName = ""] = key.split(" ");
      expect(journeyOf(binaryId, testName)).toBeDefined();
    }
  }
});

test("a SLOW annotation neither passes nor fails a test; only its terminal status decides", (): void => {
  const slowOutput = "        SLOW [  60.359s] (4/4) agentstudio-link-quiche::e2e v8_stock_sockets::item";
  expect(tallyJourneys(listedTests(listing), reportedStatuses(`${allPassLog}\n${slowOutput}`)).problems).toEqual([]);
  const slowOnly = allPassLog.split("\n").filter((line) => !line.includes("PASS [  60.487s]")).join("\n");
  expect(tallyJourneys(listedTests(listing), reportedStatuses(`${slowOnly}\n${slowOutput}`)).problems).toEqual([
    "V8 agentstudio-link-quiche::e2e v8_stock_sockets::item: no result",
  ]);
});

test("a test reported as both PASS and a failure status does not pass", (): void => {
  const flaky = `${allPassLog}\n        SIGKILL [   0.1s] (  4/4) agentstudio-link-quiche::integration turmoil_pages::cut`;
  expect(tallyJourneys(listedTests(listing), reportedStatuses(flaky)).problems).toEqual([
    "V6 agentstudio-link-quiche::integration turmoil_pages::cut: PASS, SIGKILL",
  ]);
});

test("campaigns must all print one seed, equal to the requested one when given", (): void => {
  const log = "v5 follow: hegel seed=1 test_cases=400\nwire codec: hegel seed=1 test_cases=1000";
  expect(seedsPrinted(log, "hegel seed")).toEqual(["1"]);
  expect(campaignSeed(["1"], "1", "Hegel")).toEqual({ seed: "1" });
  expect(campaignSeed(["1"], undefined, "Hegel")).toEqual({ seed: "1" });
  expect(campaignSeed(["1"], "2", "Hegel").problem).toBe("Hegel: requested 2, campaigns ran 1");
  expect(campaignSeed(["1", "2"], undefined, "Hegel").problem).toBeDefined();
  expect(campaignSeed([], undefined, "Turmoil").problem).toBeDefined();
  expect(isU64("18446744073709551615")).toBe(true);
  expect(isU64("18446744073709551616")).toBe(false);
  expect(isU64("-1")).toBe(false);
});

test("a clean, unmoved target has no problem; a dirty start, a dirty end or a moved HEAD each fail", (): void => {
  const clean = { head: "aaa", trackedClean: true };
  expect(targetProblems(clean, clean)).toEqual([]);
  expect(targetProblems({ head: "aaa", trackedClean: false }, clean)).toEqual([
    "tracked changes at the start of the run (HEAD aaa)",
  ]);
  expect(targetProblems(clean, { head: "aaa", trackedClean: false })).toEqual([
    "tracked changes at the end of the run (HEAD aaa)",
  ]);
  expect(targetProblems(clean, { head: "bbb", trackedClean: true })).toEqual([
    "HEAD moved during the run: aaa -> bbb",
  ]);
});

test("a dirty tree, a moved HEAD or drifted digests fail the run closed even when every test passed", (): void => {
  const none = { census: [], signatures: [], target: [], digests: [], journeys: [] };
  expect(runVerdict(none)).toEqual({ exit: 0, qualifiedSigned: true, printPass: true });
  const dirty = targetProblems({ head: "aaa", trackedClean: false }, { head: "aaa", trackedClean: true });
  expect(runVerdict({ ...none, target: dirty })).toEqual({ exit: 1, qualifiedSigned: false, printPass: false });
  const moved = targetProblems({ head: "aaa", trackedClean: true }, { head: "bbb", trackedClean: true });
  expect(runVerdict({ ...none, target: moved })).toEqual({ exit: 1, qualifiedSigned: false, printPass: false });
  expect(runVerdict({ ...none, digests: ["/t/a: SHA-256 changed"] }).qualifiedSigned).toBe(false);
  expect(runVerdict({ ...none, signatures: ["/t/a: ad-hoc signature"] }).exit).toBe(1);
  expect(runVerdict({ ...none, journeys: ["V8 ran no test"] })).toEqual({
    exit: 1,
    qualifiedSigned: true,
    printPass: false,
  });
});

test("the census fails for no expected executable, one missing at either end, or one not inspected", (): void => {
  const both = new Map([["/t/a", "sha256:11"]]);
  expect(censusProblems(["/t/a"], both, both, 1)).toEqual([]);
  expect(censusProblems([], new Map(), new Map(), 0)).toEqual([
    "the listing named no executable to inspect",
  ]);
  expect(censusProblems(["/t/a"], new Map(), new Map(), 0)).toEqual([
    "/t/a: missing at the start of the run",
    "/t/a: missing at the end of the run",
    "inspected 0 of 1 expected executables",
  ]);
  expect(censusProblems(["/t/a"], both, both, 0)).toEqual(["inspected 0 of 1 expected executables"]);
  expect(runVerdict({ census: ["x"], signatures: [], target: [], digests: [], journeys: [] })).toEqual({
    exit: 1,
    qualifiedSigned: false,
    printPass: false,
  });
});

test("the driver's decision fails closed when every expected executable is absent, and passes when all are present", (): void => {
  const passingLog = `${allPassLog}\nv5 follow: hegel seed=7\nturmoil rng_seed=9\n`;
  const expected = [...suiteBinaries(listing), "/t/debug/link-daemon-peer", "/t/debug/link-gateway-peer"];
  const clean = { head: "aaa", trackedClean: true };
  const evidence = {
    listing,
    log: passingLog,
    nextestExit: 0,
    start: clean,
    end: clean,
    expected,
    signatureProblems: [],
    requestedSeeds: {},
    requiredCases: [v15Case],
  };
  const present = new Map(expected.map((path) => [path, `sha256:${path}`]));
  const positive = qualifyRun({ ...evidence, before: present, after: present, inspected: expected.length });
  expect(positive.verdict).toEqual({ exit: 0, qualifiedSigned: true, printPass: true });
  expect(positive.outcomes).toHaveLength(7);
  expect(positive.outcomes.some((line) => line.startsWith("V9: 1/1 tests passed"))).toBe(true);
  expect(positive.outcomes.some((line) => line.startsWith("V16: 1/1 tests passed"))).toBe(true);
  expect(positive.passed).toBe(7);
  expect(positive.cases).toEqual(["V15 proved: 1/1 tests passed"]);

  // Signed and fenced, but a required V15 case failed: no PASS is printed.
  const failedCase = qualifyRun({
    ...evidence,
    log: passingLog.replace("PASS [   0.203s]", "FAIL [   0.203s]"),
    nextestExit: 100,
    before: present,
    after: present,
    inspected: expected.length,
  });
  expect(failedCase.verdict).toEqual({ exit: 1, qualifiedSigned: true, printPass: false });
  expect(failedCase.cases).toEqual([]);
  expect(failedCase.problems).toContain(
    "V15 proved: agentstudio-link-quiche::e2e v15_introduction_core::proved FAIL",
  );

  const absent = qualifyRun({ ...evidence, before: new Map(), after: new Map(), inspected: 0 });
  expect(absent.verdict).toEqual({ exit: 1, qualifiedSigned: false, printPass: false });
  expect(absent.outcomes).toEqual([]);
  expect(absent.passed).toBe(0);
  expect(absent.problems).toContain(`${expected[0]}: missing at the start of the run`);
  expect(absent.problems).toContain(`inspected 0 of ${expected.length} expected executables`);
});

test("an executable whose digest changed, vanished or appeared during the run is drift", (): void => {
  const before = new Map([
    ["/t/a", "11"],
    ["/t/b", "22"],
  ]);
  expect(digestDrift(before, new Map(before))).toEqual([]);
  expect(digestDrift(before, new Map([["/t/a", "11"], ["/t/b", "33"]]))).toEqual([
    "/t/b: changed during the run (22 -> 33)",
  ]);
  expect(digestDrift(before, new Map([["/t/a", "11"]]))).toEqual(["/t/b: gone by the end of the run"]);
  expect(digestDrift(new Map([["/t/a", "11"]]), before)).toEqual(["/t/b: not present at the start of the run"]);
});

test("only a strict-verified, non-ad-hoc 974QD84WVC signature with the runner's identifier qualifies", (): void => {
  const path = "/t/debug/deps/agentstudio_link_wire-e5a91411e0904d21";
  expect(expectedIdentifier(path)).toBe("dev.shravansunder.test.agentstudio_link_wire");
  expect(expectedIdentifier("/t/debug/link-daemon-peer")).toBe("dev.shravansunder.test.link-daemon-peer");
  const signed = "Identifier=dev.shravansunder.test.agentstudio_link_wire\nTeamIdentifier=974QD84WVC";
  expect(signatureProblem(path, signed, 0)).toBeUndefined();
  expect(signatureProblem(path, signed, 1)).toContain("--verify --strict failed");
  expect(signatureProblem(path, `${signed}\nSignature=adhoc`, 0)).toContain("ad-hoc");
  expect(signatureProblem(path, signed.replace("974QD84WVC", "not set"), 0)).toContain("team not set");
  expect(signatureProblem(path, signed.replace("agentstudio_link_wire", "other"), 0)).toContain("identifier");
});
