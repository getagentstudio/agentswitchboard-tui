import { expect, test } from "bun:test";
import {
  assertChronologicalOrder,
  assertQuietStream,
  parseJourneyArgs,
  assertNoTransportErrors,
  assertSearchJumpAnchored,
  assertTailRestored,
  assertTrimmedWindowBar,
  buildMultipageFixture,
} from "./native-tui-harness.ts";

const needle = "wterm-needle-beta-77";
const checkpoint = `Historical checkpoint #120 containing ${needle} for /search search jump verification.`;
const tail = "Wterm user prompt #519\nWterm assistant reply #520";

test("the default script has 520 distinct ordered messages and two live assistant batches", (): void => {
  const fixture = buildMultipageFixture(520);
  expect(buildMultipageFixture()).toEqual(fixture);
  expect(fixture.turns).toHaveLength(520);
  expect(new Set(fixture.turns.map(({ item }: (typeof fixture.turns)[number]): string => item.id)).size).toBe(
    520,
  );
  for (const [index, { sequence, item }] of fixture.turns.entries()) {
    expect(sequence).toBe(index + 1);
    expect(item.order).toBe(String(sequence));
    expect(item.body.kind).toBe(index % 2 ? "assistant" : "user");
    expect(item.body.body.text.text).toContain(`#${sequence} `);
  }
  expect(fixture.turns[119]?.item.body.body.text.text).toBe(checkpoint);
  expect(JSON.stringify(fixture).split(needle)).toHaveLength(2);
  // The submitted prompt occupies the next order before the signal arrives.
  expect(fixture.liveScript).toHaveLength(2);
  for (const [index, order, text] of [
    [0, "522", "Scripted live SSE update #521 arriving cleanly."],
    [1, "523", "Post-idle live SSE update #522 confirming quiet stream survival."],
  ] as const) {
    const batch = fixture.liveScript[index];
    expect(batch).toHaveLength(1);
    expect(batch?.[0]?.body.kind).toBe("assistant");
    expect(batch?.[0]?.order).toBe(order);
    expect(batch?.[0]?.body.body.text.text).toBe(text);
  }
});

test("turn #409 is history, while a 409 response is a failure", (): void => {
  assertNoTransportErrors("Wterm user prompt #409 verifying native TUI pagination.", "history");
  for (const error of [
    "409",
    "HTTP 409 Conflict",
    "UnexpectedStatus",
    "endpoint unavailable",
    "Session unavailable",
    "Refresh · Reconnect",
  ]) {
    expect((): void => assertNoTransportErrors(error, "screen")).toThrow("screen");
  }
});

test("chronology rejects replay, duplicates and insufficient evidence", (): void => {
  expect(assertChronologicalOrder(tail, "tail")).toEqual([519, 520]);
  expect(assertChronologicalOrder("#1 #3", "gap")).toEqual([1, 3]);
  for (const screen of ["#520 #519", "#519 #519", "#520", ""]) {
    expect((): readonly number[] => assertChronologicalOrder(screen, "order")).toThrow("order");
  }
});

test("a trimmed window must advertise a usable live tail", (): void => {
  assertTrimmedWindowBar("#119 #120\nReload live tail", "trim");
  for (const screen of [tail, "409 Reload live tail", "Refresh · Reconnect\nReload live tail"]) {
    expect((): void => assertTrimmedWindowBar(screen, "trim")).toThrow("trim");
  }
});

test("restoration requires the exact tail in order and a cleared trim indicator", (): void => {
  assertTailRestored(tail, 520, "restored");
  for (const screen of [
    "#399 #400",
    "#519 #5200",
    "#520 #519",
    tail + "\nReload live tail",
    tail + "\n409",
  ]) {
    expect((): void => assertTailRestored(screen, 520, "restored")).toThrow("restored");
  }
});

test("the hit and needle must both be above the fold after search closes", (): void => {
  assertSearchJumpAnchored("\n".repeat(11) + checkpoint, needle, 120, "jump");
  assertSearchJumpAnchored("\n".repeat(12) + checkpoint + "\n".repeat(23), needle, 120, "jump");
  assertSearchJumpAnchored("\n".repeat(17) + checkpoint + "\n".repeat(18), needle, 120, "jump");
  const below = "\n".repeat(18);
  const remaining = "\n".repeat(17);
  expect((): void => assertSearchJumpAnchored(below + checkpoint + remaining, needle, 120, "jump")).toThrow(
    "jump expected hit and needle in top half (rows 1–18)",
  );
  for (const screen of [
    "#120" + below + needle + remaining,
    needle + below + "#120" + remaining,
    "#1200 " + needle,
    "Search sessions\n" + checkpoint,
    "UnexpectedStatus\n" + checkpoint,
  ]) {
    expect((): void => assertSearchJumpAnchored(screen, needle, 120, "jump")).toThrow("jump");
  }
});

test("mode defaults distinguish quick runs from 50-second idle and grid captures", (): void => {
  for (const [mode, idleSeconds, screenshots] of [
    ["all", 50, "automatic"],
    ["idle", 50, "off"],
    ["core", 0, "off"],
    ["grids", 0, "automatic"],
  ] as const) {
    expect(parseJourneyArgs(["--out", "/tmp/evidence", "--mode", mode])).toEqual({
      kind: "run",
      out: "/tmp/evidence",
      mode,
      idleSeconds,
      screenshots,
    });
  }
  expect(parseJourneyArgs(["--out", "/tmp/evidence", "--no-screenshots"])).toMatchObject({
    mode: "all",
    screenshots: "off",
  });
  for (const invalid of [
    ["--mode", "wrong"],
    ["--idle-seconds", "-1"],
    ["--idle-seconds", "0"],
    ["--screenshots", "--no-screenshots"],
  ]) {
    expect((): void => {
      parseJourneyArgs(["--out", "/tmp/evidence", ...invalid]);
    }).toThrow();
  }
});

test("a live observation must span the quiet interval without a reconnect", (): void => {
  const open = "fixture-observe-open id=1 epoch=1 sequence=520\n";
  const closed = open + "fixture-observe-close id=1\n";
  assertQuietStream(open, open + "fixture-published epoch=1 sequence=521\n");
  expect((): void => assertQuietStream(closed, closed)).toThrow();
  expect((): void => assertQuietStream(open, closed + open)).toThrow();
  expect((): void => assertQuietStream(open, "")).toThrow();
});
