import { expect, test } from "bun:test";
import { addPage, agentText, dialogRows, unattributedRows } from "./approval-dialog-rows.ts";
import { showsToolFields } from "./tool-request-journeys.ts";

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

test("the tool journey requires each Field label before the agent bar", () => {
  const shown = frame([
    "The agent asks:", "│ Update the sample", "Tool: │ run_command", "Input:",
    "Field: │ command", "│   check sample",
    "Field: │ args", '│   ["a b",true]',
    "Field: │ count", "│   9007199254740993",
  ], "── ↓ 40 more below ");
  const matches = (raw: string) => showsToolFields(raw, "Approval 1/2");
  expect(matches(shown)).toBe(true);
  for (const name of ["command", "args", "count"]) {
    expect(matches(shown.replace(`Field: │ ${name}`, `│   Field: │ ${name}`))).toBe(false);
  }
  expect(matches(shown.replace("│   check sample", "│ check sample"))).toBe(false);
});

test("new tool labels belong to Switchboard, with the supplied text behind a bar", () => {
  const rows = ["Tool: │ run_command", "Input:", "Field: │ command", "  │ continued",
    "Change 1 of 2 · │ one", "New file · │ two", "The agent adds:", "Places:", "Line 42 · │ sample",
    "Not shown here:", "image · 1.5 MB · │ shot.png", "This Mac's Switchboard is too old to show this request.",
    "Update it, or answer on the web.", "Shortened by an older version."];
  expect(unattributedRows(rows)).toEqual([]);
  expect(unattributedRows(["Tool: dangerous","Field: unmarked","[a] Allow once"])).toEqual(["Tool: dangerous","Field: unmarked","[a] Allow once"]);
});

import { shownForDecision } from "./approval-dialog-rows.ts";
test("a request must remain visible through the decision interval", () => {
  let now = 0;
  const shown = shownForDecision("Read guide", () => now);
  expect(shown("Read guide")).toBe(false);
  now = 699;
  expect(shown("Read guide")).toBe(false);
  expect(shown("Loading approvals")).toBe(false);
  now = 700;
  expect(shown("Read guide")).toBe(false);
  now = 1400;
  expect(shown("Read guide")).toBe(true);
});
