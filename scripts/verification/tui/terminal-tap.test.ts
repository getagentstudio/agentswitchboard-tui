import { expect, test } from "bun:test";
import { terminalTap } from "./terminal-tap.ts";

for (const width of [38, 120]) {
  test(`a tap at ${width} columns addresses the control in terminal cells`, () => {
    const row = "界  Reload live tail".padEnd(width - 1);
    expect(terminalTap("history\n" + row, "Reload live tail")).toBe("\x1b[<0;6;2M\x1b[<0;6;2m");
    expect(() => terminalTap(row, "Remove files")).toThrow("Remove files");
    expect(terminalTap("│ Allow once\n  Allow once", "Allow once")).toBe("\x1b[<0;4;2M\x1b[<0;4;2m");
  });
}

test("a tap reaches the word in the open window, not the same word behind it", () => {
  const frame = "  Reload live tail\n  │Reload live tail      │\n  Reload live tail";
  expect(terminalTap(frame, "Reload live tail")).toBe("\x1b[<0;5;2M\x1b[<0;5;2m");
});
