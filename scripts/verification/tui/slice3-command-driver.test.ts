import { expect, test } from "bun:test";
import { clipboardWrites, saysTurnIsRunning, splitScreen } from "./slice3-command-driver.ts";
import { buildCommandFixture } from "./slice3-command-journeys.ts";

test("a docked side chat never mixes with the transcript beside it", (): void => {
  const { main, panel } = splitScreen(
    [
      "  tabs                Daily fixture",
      "  Wterm assistant     Side chat  /btw  _fixture  [split]",
      "  reply #520          You: a wrapped",
      "  Interrupt turn      question",
    ].join("\n"),
  );
  expect(main).toBe("tabs Wterm assistant reply #520 Interrupt turn");
  expect(panel).toBe("Daily fixture Side chat /btw _fixture [split] You: a wrapped question");
});

test("a full side chat leaves no visible transcript", (): void => {
  const view = splitScreen("Side chat /btw [full]\nThinking...");
  expect(view.main).toBe("");
  expect(view.panel).toContain("Thinking...");
  expect(splitScreen("Wterm assistant reply #520").panel).toBe("");
});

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
