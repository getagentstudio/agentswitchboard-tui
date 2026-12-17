import { expect, test } from "bun:test";
import { assertV4WatchCountAndClose, checkHistoryReceipts } from "./fixture-receipts.ts";

test("history evidence is scoped to one request and preserves exact cursor strings", (): void => {
  const history = {
    kind: "gateway-frame-consumed",
    requestId: "matching",
    frame: "history",
    pid: 7,
    at: 1,
    epoch: "1",
    sequence: "9007199254740993",
  };
  const wrong = { ...history, requestId: "different" };
  expect(() =>
    checkHistoryReceipts([history, wrong], "matching", [
      { epoch: "1", sequence: "9007199254740993" },
    ]),
  ).not.toThrow();
  expect(() =>
    checkHistoryReceipts([wrong], "matching", [{ epoch: "1", sequence: "9007199254740993" }]),
  ).toThrow();
  expect(() =>
    checkHistoryReceipts([history, history], "matching", [
      { epoch: "1", sequence: "9007199254740993" },
    ]),
  ).toThrow();
  expect(() =>
    checkHistoryReceipts([{ ...history, text: "unexpected" }], "matching", [
      { epoch: "1", sequence: "9007199254740993" },
    ]),
  ).toThrow();
});

test("history evidence rejects the wrong epoch even with an exact sequence and request", (): void => {
  const history = {
    kind: "gateway-frame-consumed",
    requestId: "matching",
    frame: "history",
    pid: 7,
    at: 1,
    epoch: "1",
    sequence: "9007199254740993",
  };
  expect(() =>
    checkHistoryReceipts([history], "matching", [{ epoch: "1", sequence: "9007199254740993" }]),
  ).not.toThrow();
  expect(() =>
    checkHistoryReceipts([{ ...history, epoch: "42" }], "matching", [
      { epoch: "1", sequence: "9007199254740993" },
    ]),
  ).toThrow();
});

test("history evidence compares ordered decimal cursor pairs without normalization", (): void => {
  const first = {
    kind: "gateway-frame-consumed",
    requestId: "matching",
    frame: "history",
    pid: 7,
    at: 1,
    epoch: "1",
    sequence: "9007199254740992",
  };
  const second = { ...first, at: 2, sequence: "9007199254740993" };
  const expected = [
    { epoch: "1", sequence: "9007199254740992" },
    { epoch: "1", sequence: "9007199254740993" },
  ];
  expect(() => checkHistoryReceipts([first, second], "matching", expected)).not.toThrow();
  expect(() => checkHistoryReceipts([second, first], "matching", expected)).toThrow();
  expect(() =>
    checkHistoryReceipts([{ ...first, epoch: "01" }, second], "matching", expected),
  ).toThrow();
});

test("F6 (V4): rejects premature stream end with fewer than 3 compared items or unmatched source close", (): void => {
  expect(
    assertV4WatchCountAndClose({
      observedItems: 3,
      expectedItems: 3,
      closeLinesBefore: [],
      closeLinesAfter: ["fixture-observe-close id=1"],
    }),
  ).toBe("fixture-observe-close id=1");

  for (const premature of [0, 1, 2]) {
    expect(() =>
      assertV4WatchCountAndClose({
        observedItems: premature,
        expectedItems: 3,
        closeLinesBefore: [],
        closeLinesAfter: ["fixture-observe-close id=1"],
      }),
    ).toThrow(/ended prematurely/);
  }

  expect(() =>
    assertV4WatchCountAndClose({
      observedItems: 3,
      expectedItems: 3,
      closeLinesBefore: ["fixture-observe-close id=1"],
      closeLinesAfter: ["fixture-observe-close id=1"],
    }),
  ).toThrow(/expected exactly 1 new fixture-observe-close/);
});
