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
  let running = 0;
  let most = 0;
  const results = await inBatches([5, 1, 3, 2], 2, async (value) => {
    most = Math.max(most, ++running);
    await Bun.sleep(value);
    running--;
    return value * 2;
  });
  expect(results).toEqual([10, 2, 6, 4]);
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
