import { expect, test } from "bun:test";
import { clipboardWrites, saysTurnIsRunning, sourceChatVisible } from "./slice3-command-driver.ts";
import { buildCommandFixture } from "./slice3-command-journeys.ts";

test("the running status is not a refusal", (): void => {
  expect(saysTurnIsRunning("Interrupt turn Running")).toBe(false);
  expect(saysTurnIsRunning("Interrupt turn Refused: turnRunning")).toBe(true);
  expect(saysTurnIsRunning("Interrupt turn Running TurnRunning x")).toBe(true);
  expect(saysTurnIsRunning("Can't compact while a turn is running")).toBe(true);
});

test("copied text is read from OSC 52 with either terminator", (): void => {
  const copy = (text: string, end: string): string =>
    `\x1b]52;c;${Buffer.from(text).toString("base64")}${end}`;
  const bytes = Buffer.from(`before${copy("één", "\x07")}between${copy("**two**\n", "\x1b\\")}after`);
  expect(clipboardWrites(bytes)).toEqual(["één", "**two**\n"]);
  expect(clipboardWrites(Buffer.from("\x1b[2J no copy"))).toEqual([]);
});

test("the command fixture appends one later live batch", (): void => {
  const script = buildCommandFixture().liveScript;
  expect(script).toHaveLength(3);
  expect(script.map((batch) => batch[0]?.order)).toEqual(["522", "523", "524"]);
});

test("a question in a tab title is separate from the source transcript", () => {
  const title = "Source    btw: concurrency now   +";
  const source = title + "\nDaily fixture assistant reply";
  expect(sourceChatVisible(source, "concurrency now")).toBe(true);
  expect(sourceChatVisible(source + "\n┃ concurrency now", "concurrency now")).toBe(false);
  expect(sourceChatVisible(title, "concurrency now")).toBe(false);
});
