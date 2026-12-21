import { expect, test } from "bun:test";
import { portableTextMetrics } from "#app/session/text-width-metrics";
import { vendoredStringWidthMetrics } from "../../tests/support/vendored-text-metrics.ts";

test("terminal columns match Bun for explicit clusters and 512 seeded post-sanitizer strings", (): void => {
  const alphabet = [
    "a",
    " ",
    "~",
    "你",
    "好",
    "中",
    "Ａ",
    "ｶ",
    "한",
    "\u1100\u1161",
    "\u1100\u1161\u11a8",
    "e\u0301",
    "🐚",
    "👨‍👩‍👧‍👦",
    "1️⃣",
    "▸",
    "★",
    "…",
    "\u200b",
    "\ufeff",
  ];
  let seed = 0x1b2;
  const draw = (): number => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0);
  const cases = ["", ...alphabet, "ｶﾞ", "1\u20e3", "\u0301", "❤\ufe0f"];
  for (let i = 0; i < 512; i++)
    cases.push(
      Array.from(
        { length: 1 + ((draw() >>> 24) % 64) },
        () => alphabet[(draw() >>> 8) % alphabet.length],
      ).join(""),
    );
  let differences = 0;
  for (const value of cases) {
    const expected = Bun.stringWidth(value);
    if (vendoredStringWidthMetrics.measureWidth(value) !== expected) differences++;
    expect({ value, width: portableTextMetrics.measureWidth(value) }).toEqual({
      value,
      width: expected,
    });
  }
  console.info("Vendored width differences", differences, "of", cases.length);
});
