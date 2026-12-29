import { expect, test } from "bun:test";
import { contactSheet } from "./capture-sheet.ts";

test("missing captures stay visible and refusals come before the ordinary transcript", (): void => {
  const html = contactSheet("captures", []);
  for (const expected of ["48x24","80x30","120x36","Missing","queue-paused","09-fork-refusal","transcript","start-waiting","start","declined","middle","end","allowed","not-shown"]) expect(html).toContain(expected);
  for (const key of ["start","declined","middle","end","allowed","not-shown"]) expect(html).toContain("<h2>"+key+"</h2>");
  expect(html.indexOf("09-fork-refusal")).toBeLessThan(html.indexOf("14-core-transcript"));
  expect(html).not.toContain("PASS");
});

test("paired revisions and grid-first PNGs stay in the correct cells", () => {
  const html = contactSheet("captures", ["captures/run"], () => [
    "3f72825fea1b-queue-paused-48x24.png", "a57e04a2c51a-queue-paused-48x24.png",
    "80x30-declined.png", "120x36-declined.jpg", "primary-transcript.png",
  ]);
  const row = (key: string) => html.split("<h2>" + key + "</h2>")[1]?.split("</section>")[0] ?? "";
  expect(row("queue-paused")).toContain('<figcaption>48x24</figcaption><p>Before</p><a href="run/3f72825fea1b-queue-paused-48x24.png"');
  expect(row("queue-paused")).toContain('<p>After</p><a href="run/a57e04a2c51a-queue-paused-48x24.png"');
  expect(row("declined")).toContain('<figcaption>80x30</figcaption><a href="run/80x30-declined.png"');
  expect(row("transcript")).toContain('<figcaption>120x36</figcaption><a href="run/primary-transcript.png"');
  expect(html).not.toContain(".jpg");
});

test("two filenames for the same state and grid are rejected", () => {
  expect(() => contactSheet("captures", ["one", "two"], (folder) =>
    folder === "one" ? ["48x24-start.png"] : ["a57e04a2c51a-start-48x24.png"],
  )).toThrow("Duplicate picture for start at 48x24");
});
