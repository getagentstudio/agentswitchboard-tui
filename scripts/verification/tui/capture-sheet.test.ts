import { expect, test } from "bun:test";
import { contactSheet } from "./capture-sheet.ts";

test("missing captures stay visible and refusals come before the ordinary transcript", (): void => {
  const html = contactSheet("captures", []);
  for (const expected of ["48x24","80x30","120x36","Missing","queue-paused","09-fork-refusal","transcript","start-waiting","start","declined","middle","end","allowed","not-shown"]) expect(html).toContain(expected);
  for (const key of ["start","declined","middle","end","allowed","not-shown"]) expect(html).toContain("<h2>"+key+"</h2>");
  expect(html.indexOf("09-fork-refusal")).toBeLessThan(html.indexOf("14-core-transcript"));
  expect(html).not.toContain("PASS");
});
