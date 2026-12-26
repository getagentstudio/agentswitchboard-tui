import { expect, test } from "bun:test";
import { addPage, agentText, dialogRows, unattributedRows } from "./approval-dialog-rows.ts";

const frame = (body: readonly string[], divider: string): string =>
  ["history", "xx Approval 1/2  ← →  xx", ...body.map((row) => `xx ${row.padEnd(24)} xx`)]
    .concat(`xx ${divider.padEnd(24, "─")} xx`, "xx [a] Allow once xx")
    .join("\n");

test("reads the rows between the heading and the divider, and how many are below", () => {
  const shown = frame(["The agent asks:", "│ bash", "│"], "── ↓ 12 more below ");
  expect(dialogRows(shown, "Approval 1/2")).toEqual({
    body: ["The agent asks:", "│ bash", "│"],
    below: 12,
  });
  expect(dialogRows(frame([], "──"), "Approval 1/2")).toEqual({ body: [], below: 0 });
  expect(dialogRows(shown, "Approval 2/2")).toBeUndefined();
  expect(dialogRows("Approval 1/2\nLoading", "Approval 1/2")).toBeUndefined();
});

test("joins overlapping and touching pages without losing or repeating a row", () => {
  const rows = Array.from({ length: 9 }, (_, index) => `│ step ${index}`);
  for (const pages of [
    [rows.slice(0, 4), rows.slice(4, 8), rows.slice(5, 9)],
    [rows.slice(0, 5), rows.slice(1, 6), rows.slice(4, 9), rows.slice(4, 9)],
  ]) {
    expect(pages.reduce(addPage, [] as readonly string[])).toEqual(rows);
  }
});

test("names a row that only looks like Switchboard's", () => {
  const body = ["The agent asks:", "│ [a] Allow once", "[a] Allow once", "│", "Esc close"];
  expect(unattributedRows(body)).toEqual(["[a] Allow once", "Esc close"]);
  expect(agentText(["The agent asks:", "│ cargo te", "│ st --all"])).toBe("cargotest--all");
});
