import assert from "node:assert/strict";
import { expect, test } from "bun:test";
import {
  deepCount,
  deepSearchFixture,
  depth600Needle,
  depth601Needle,
  groupedHistoryFixture,
  itemLimitBytes,
  largeItemFixture,
  numberAtDepth,
  unloadedChangesFixture,
} from "./closure-fixtures.ts";
import { parseGatewayCounters, structuredContent, toolRequestBody } from "./gateway-tool-client.ts";
import {
  adopted,
  assertUnbroken,
  CaseRecorder,
  exitCodes,
  inBatches,
  messageNumbers,
  verdictOf,
  type ScenarioResult,
} from "./journey-case-recorder.ts";
import { checkRefusedNewest, newestTooLarge, checkLostFrame, linkBanner, verifyReconnectedHistory } from "./stage1-journeys.ts";
import { openHomeWithoutNotice } from "./client-journeys.ts";
import { claudeResultVisible, checkClaudeFrame, checkClaudeResult, showsClaudePreview, showsClaudeReady } from "./live-claude-journeys.ts";
import { selectScenarios } from "./verify-stage1-and-paging-wterm.ts";

const scenario = (...cases: ScenarioResult["cases"]): ScenarioResult => ({
  name: "s",
  cases,
  errors: [],
  milliseconds: 1,
});

test("a differing observation is a finding, a missing one is a failure", async (): Promise<void> => {
  const cases = new CaseRecorder({ a: "first", b: "second", c: "third", d: "fourth" });
  await cases.check("a", () => {});
  await cases.check("b", () => adopted(false, "saw nothing"));
  await cases.check("c", () => Promise.reject(new Error("Timed out waiting for c")));
  expect(cases.complete().map(({ id, result }) => [id, result])).toEqual([
    ["a", "PASS"],
    ["b", "FINDING"],
    ["c", "FAIL"],
    // Never reached, so it can't be left out of the receipt.
    ["d", "FAIL"],
  ]);
  expect(cases.results[1]?.observed).toBe("saw nothing");
  await expect(cases.check("a", () => {})).rejects.toThrow("checked twice");
  await expect(cases.check("undeclared", () => {})).rejects.toThrow("no adopted outcome");
});

test("only a run with every check passing exits zero", (): void => {
  const pass = { id: "a", result: "PASS", outcome: "o" } as const;
  const finding = { ...pass, result: "FINDING" } as const;
  const fail = { ...pass, result: "FAIL" } as const;
  expect(verdictOf([scenario(pass)])).toBe("PASS");
  expect(verdictOf([scenario(pass, finding)])).toBe("FINDINGS");
  expect(verdictOf([scenario(finding, fail)])).toBe("FAIL");
  expect(verdictOf([{ ...scenario(pass), errors: ["socket left"] }])).toBe("FAIL");
  expect(verdictOf([])).toBe("FAIL");
  expect(Object.entries(exitCodes).filter(([, code]) => code === 0)).toEqual([["PASS", 0]]);
});

test("message order rejects reversed, doubled and missing rows", (): void => {
  const screen = (...numbers: number[]): string =>
    numbers.map((number) => `  ┃  Message #${number} of the numbered history.`).join("\n");
  expect(messageNumbers(screen(7, 8, 9))).toEqual([7, 8, 9]);
  assertUnbroken([7, 8, 9], "in order");
  for (const wrong of [[9, 8, 7], [7, 8, 8], [7, 9], [7], []])
    expect(() => assertUnbroken(wrong, "wrong")).toThrow();
});

test("batches keep their order and their limit", async (): Promise<void> => {
  // Each item is held until the test lets it go, so the finishing order is chosen and not timed.
  const items = [0, 1, 2, 3].map((value) => ({
    value,
    started: Promise.withResolvers<void>(),
    release: Promise.withResolvers<void>(),
  }));
  const [first, second, third, fourth] = items;
  assert(first && second && third && fourth);
  const running = new Set<number>();
  let most = 0;
  const results = inBatches(items, 2, async ({ value, started, release }) => {
    running.add(value);
    most = Math.max(most, running.size);
    started.resolve();
    await release.promise;
    running.delete(value);
    return value * 2;
  });
  await Promise.all([first.started.promise, second.started.promise]);
  expect([...running]).toEqual([0, 1]);
  // The first item stays held while the others finish, so completion order differs from item order.
  second.release.resolve();
  await third.started.promise;
  expect([...running]).toEqual([0, 2]);
  third.release.resolve();
  await fourth.started.promise;
  expect([...running]).toEqual([0, 3]);
  fourth.release.resolve();
  first.release.resolve();
  expect(await results).toEqual([0, 2, 4, 6]);
  expect(most).toBe(2);
});

test("the large item is exactly the size asked for", (): void => {
  for (const bytes of [itemLimitBytes, itemLimitBytes + 1, 100_000]) {
    const item = largeItemFixture(bytes).turns[1]?.item;
    expect(Buffer.byteLength(JSON.stringify(item))).toBe(bytes);
  }
});

test("the deep hits sit at depths 600 and 601, once each", (): void => {
  const { turns } = deepSearchFixture();
  expect(turns).toHaveLength(deepCount);
  for (const [depth, needle] of [
    [600, depth600Needle],
    [601, depth601Needle],
  ] as const) {
    const hits = turns.filter(({ item }) => JSON.stringify(item).includes(needle));
    expect(hits.map(({ item }) => item.order)).toEqual([String(numberAtDepth(depth))]);
    expect(turns.length - turns.findIndex((turn) => turn === hits[0])).toBe(depth);
  }
});

test("grouped and unloaded fixtures say what their journeys rely on", (): void => {
  const grouped = groupedHistoryFixture(4).turns.map(({ item }) => item);
  expect(grouped).toHaveLength(8);
  expect(new Set(grouped.map(({ id }) => id)).size).toBe(8);
  expect(new Set(grouped.slice(1, 4).map(({ turn }) => turn)).size).toBe(1);
  const { turns, liveScript } = unloadedChangesFixture(60);
  const [batch = []] = liveScript;
  const known = new Set(turns.map(({ item }) => item.id));
  // All but the last change an existing item, so none of them is a new row.
  expect(batch.map(({ id }) => known.has(id))).toEqual([...Array(6).fill(true), false]);
});

test("gateway counters are read from the tool's answer, and a refusal is not an answer", (): void => {
  const counters = {
    pageRequestsTotal: 1,
    sourceReadsTotal: 2,
    sourceCancelsTotal: 0,
    searchRequestsTotal: 0,
    activeSlots: 0,
    copyBytesCurrent: 930,
    copyBytesPeak: 14880,
    unloadedChangesCurrent: 0,
    dirtyRangesMarkedTotal: 0,
    sessionsCached: 1,
  };
  const body = JSON.stringify({ result: { structuredContent: { ...counters, later: "ignored" } } });
  expect(parseGatewayCounters(structuredContent(body))).toEqual(counters);
  expect(structuredContent('{"envelopeError":{"code":"frameTooLarge"}}')).toBeUndefined();
  expect(() => parseGatewayCounters(undefined)).toThrow();
  expect(() => parseGatewayCounters({ ...counters, copyBytesCurrent: "930" })).toThrow();
});

test("a request body grows by one byte for each byte of text", (): void => {
  const size = (text: string): number => Buffer.byteLength(toolRequestBody("tool", { text }));
  expect(size("p".repeat(1000)) - size("")).toBe(1000);
});

test("every case has one owner, and --only selects or refuses", (): void => {
  const all = selectScenarios([]);
  const ids = all.flatMap(({ outcomes }) => Object.keys(outcomes));
  expect(new Set(ids).size).toBe(ids.length);
  expect(new Set(all.map(({ name }) => name)).size).toBe(all.length);
  // Evidence paths and capture names are made from scenario names.
  expect(all.every(({ name }) => /^[a-z0-9-]+$/.test(name))).toBe(true);
  expect(selectScenarios(["depth-601"]).map(({ name }) => name)).toEqual(["depth-601"]);
  expect(selectScenarios(["paging", "depth-601"])).toHaveLength(selectScenarios(["paging"]).length);
  expect(() => selectScenarios(["nothing"])).toThrow("unknown --only");
});

test("each client journey has all three required widths and distinct capture names", (): void => {
  const selected = selectScenarios(["client"]);
  const names = new Set(selected.map((scenario) => scenario.name));
  for (const name of ["file-home","file-home-large","file-home-refused","file-png","file-pdf","file-pdf-refused","file-pair","file-large","file-type","file-older","file-clipboard","file-load","file-refused","file-cut","file-escape","file-ctrl-c","file-retry","file-return","file-expiry","mention-file", "mention-folder", "mention-missing", "mention-older", "empty-machine", "choose-on-enter", "start-first", "start-refused", "start-retry", "one-workspace", "many-workspaces", "attached-agents", "attached-models", "attached-effort", "home-agents", "home-models", "home-effort", "agent-skill", "agent-command", "older-router", "setting-refused", "codex-catalog"]) {
    for (const grid of ["48x24", "80x30", "120x36"]) expect(names.has(`${name}-${grid}`)).toBe(true);
  }
  expect(names.has("codex-catalog-80x24")).toBe(true);
  expect(names.size).toBe(selected.length);
});

test("reconnect checks the settled transcript and still rejects every stale result", async () => {
  const replacement = "Fixture history from replacement snapshot";
  const partial = [replacement, "Message #53", "Reconnect      esc", linkBanner].join("\n");
  const check = (settled: string) => verifyReconnectedHistory({
    async visible(_label, text) {
      expect(text).toBe(replacement);
      return partial;
    },
    async settle() { return settled; },
  });
  await check(replacement);
  await expect(check(replacement + "\nMessage #53")).rejects.toThrow("old rows or banner remain");
  await expect(check(replacement + "\n" + linkBanner)).rejects.toThrow("old rows or banner remain");
  await expect(check(replacement + "\nConnection lost at 14:32.")).rejects.toThrow("old rows or banner remain");
  await expect(check("")).rejects.toThrow("replacement history disappeared");
});

test("/new catches even a transient notice and restores the output listener", async () => {
  const prior = () => {};
  const pty: { onOutput?: (at: number) => void } = { onOutput: prior };
  let frame = "";
  const check = (during: string) => openHomeWithoutNotice({
    pty,
    raw: () => frame,
    async type(text) { expect(text).toBe("/new"); },
    send(...keys) {
      expect(keys).toEqual(["Enter"]);
      frame = during;
      pty.onOutput?.(1);
      frame = "New session";
      pty.onOutput?.(2);
    },
    async gone() { return frame; },
    async visible() { return "Claude · Code"; },
    async settle() { return frame; },
  });
  await check("New session");
  await expect(check("┃  Agent not found: Claude · Code  x  ┃")).rejects.toThrow("notice");
  expect(pty.onOutput).toBe(prior);
});

test("daily includes whole tool requests and the existing queue and approval scenarios", () => {
  const names = selectScenarios(["daily"]).map((scenario) => scenario.name);
  for (const grid of ["48x24", "80x30", "120x36"]) expect(names).toContain("whole-request-" + grid);
  expect(names).toContain("approval-spoof-48x24");
  expect(names).toContain("queued-prompts");
  expect(new Set(names).size).toBe(names.length);
});

test("live-claude covers each grid and catches false positives in commands and output", () => {
  expect(selectScenarios(["live-claude"]).map(({ name }) => name)).toEqual([
    "live-claude-120x36", "live-claude-80x30", "live-claude-48x24",
  ]);
  for (const raw of ["• tool", "┆ ⠋ tool ┆", "Unsupported item (usage)", "Claude · model not known", "Claude ·  · 7.0s"]) {
    expect(() => checkClaudeFrame(raw)).toThrow();
  }
  const command = "$ sh -c echo STEP7-ALLOW-OK";
  expect(() => checkClaudeResult(command, "echo", false)).toThrow();
  const output = "STEP7_LINE_01_VERIFICATION_PADDING_TEXT\nSTEP7-ALLOW-OK";
  checkClaudeResult(command + "\n" + output, "echo", false);
  const wrapped = "  ┃  $ sh -c \"echo STEP7_LINE_01_VERIFICA\n  ┃  TION_PADDING_TEXT\n  ┃  STEP7_LINE_01_VERIFICATION_PADDING_T    █\n  ┃  EXT                                     █\n  ┃  STEP7-ALLOW-OK                          █";
  expect(claudeResultVisible(wrapped, "STEP7_LINE_01", false)).toBe(true);
  checkClaudeResult(wrapped, "STEP7_LINE_01", false);
  expect(() => checkClaudeResult(command + "\n```console\n" + output + "\n```", "echo", false)).toThrow();
  expect(() => checkClaudeResult(command + "\nSTEP7_LINE_01_VERIFICATION_PADDING_TEXT", "echo", false)).toThrow();
  expect(() => checkClaudeResult("$ sh -c sleep 15\n```\nUser refused permission to run tool\n```", "sleep 15", true)).toThrow();
  expect(() => checkClaudeResult("$ sh -c sleep 15\nFailed", "sleep 15", true)).toThrow();
  checkClaudeResult("$ sh -c sleep 15\nUser refused permission to run tool", "sleep 15", true);
});

test("live-claude distinguishes the approval preview, shell result and final idle state", () => {
  expect(showsClaudePreview("⠋ sh -c sleep 15 …", "sleep 15")).toBe(true);
  expect(showsClaudePreview("  ┃  ⠋ sh -c \"echo STEP7_LINE_01_VERIFICA\n  ┃    T…    █", "STEP7_LINE_01")).toBe(true);
  expect(showsClaudePreview("$ sh -c sleep 15 …", "sleep 15")).toBe(false);
  expect(showsClaudePreview("sleep 15\n…", "sleep 15")).toBe(false);
  expect(showsClaudeReady("Answer text")).toBe(true);
  expect(showsClaudeReady("esc interrupt\nAnswer text")).toBe(false);
  expect(showsClaudeReady("Running\nReady")).toBe(false);
  expect(showsClaudeReady("Running")).toBe(false);
  expect(showsClaudeReady("Ready")).toBe(false);
  for (const raw of ['◈ [{"id":"mode"}]', '"currentValue":"plan"']) {
    expect(() => checkClaudeFrame(raw)).toThrow("raw settings");
  }
});

test("the signed watched-turn set covers each transition on all three grids", () => {
  const names = selectScenarios(["watched-turn"]).map(({ name }) => name);
  expect(names).toHaveLength(20);
  expect(names).toContain("returning-approval");
  expect(names).toContain("background-tabs");
  for (const scenario of ["approval-while-watching", "approval-after-new", "turn-from-outside", "router-restart", "reconnect-during-turn", "compact-after-end"]) {
    for (const grid of ["120x36", "80x30", "48x24"]) expect(names).toContain(scenario + "-" + grid);
  }
});

test("a lost link shows the muted recovery line without a turn result", () => {
  const line = linkBanner;
  checkLostFrame(line);
  for (const stale of ["Ready","Running","Session failed","The live link to this session was lost"]) {
    expect(() => checkLostFrame(line + "\n" + stale)).toThrow("invented an outcome");
  }
});

test("a page refusal must survive a settled, still-open observation", () => {
  const log = "fixture-read-page id=1 ended=ItemTooLarge\nfixture-observe-open id=1\n";
  const frame = newestTooLarge;
  expect(() => checkRefusedNewest(log, frame)).toThrow();
  const followed = log + "gateway-dispatch tool=session_approvals_list";
  checkRefusedNewest(followed, frame);
  for (const bad of ["fixture-observe-close", "gateway-observation-close", "fixture-read-page id=2"]) {
    expect(() => checkRefusedNewest(followed + "\n" + bad, frame)).toThrow();
  }
  expect(() => checkRefusedNewest(followed, frame + "\nConnection lost")).toThrow();
});

test("call 2 waits for its own refusal even when another one is still visible", () => {
  const denied = "User refused permission to run tool";
  const pending = "$ sh -c earlier\n" + denied + "\n$ sh -c sleep 15";
  expect(claudeResultVisible(pending, "sleep 15", true)).toBe(false);
  expect(claudeResultVisible(pending + "\nUser refused permission\n to run tool", "sleep 15", true)).toBe(true);
});
