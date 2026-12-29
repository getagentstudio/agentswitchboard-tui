import { expect, test } from "bun:test";
import { checkInterfaceWords, noticeText } from "./interface-words.ts";

test("notices and waiting reasons use sentences even when the transcript discusses protocol errors", (): void => {
  checkInterfaceWords(["Message #409 contains UnexpectedStatus and forkUnsupported", "1 waiting · after this turn"], "transcript");
  for (const line of ["x ┃ ForkUnsupported", "Error: declared error 400", "1 waiting · stopSettling", "Refused: UnexpectedStatus", "x ┃ HTTP 502", "Not sent: agentCannot", "Cancelled: stageRetired"]) {
    expect((): void => checkInterfaceWords([line], "frame")).toThrow("frame");
  }
});

test("wrapped notices reject API tags but permit English explanations", (): void => {
  checkInterfaceWords(["1 waiting · held: the Router was restarted", "2. draft · held: you stopped the turn"], "queue");
  for (const line of ["1 waiting · restarted", "1 waiting · held: stopSettling", " ┃ SessionCommandRefused: A turn is   x  ┃", "Error: NamedTurnRequired"]) {
    expect((): void => checkInterfaceWords([line], "frame")).toThrow("frame");
  }
});

test("the 48-column Router notice reads across the close key", () => {
  const lines = [
    "  ┃ ┃  The Router on another Mac is       x  ┃",
    "    ┃  older. Update it to use this.         ┃",
    "    ┃                                        ┃",
    "  ┃  Transport: sessionStarted (transcript)",
  ];
  expect(noticeText(lines)).toEqual(["The Router on another Mac is older. Update it to use this."]);
  checkInterfaceWords(lines, "older-router");
});

test("scan titled bodies and continuations independently of the transcript beneath them", () => {
  const title = "  ┃ ┃  Not changed                        x  ┃";
  const row = (text: string) => "  ┃ ┃  " + text.padEnd(38) + "┃";
  const frame = [title, row(""), row("Transport: Failed to switch model:"), row("This agent no longer offers that.")];
  expect(() => checkInterfaceWords(frame, "setting-refused")).toThrow("setting-refused");
  for (const body of [
    ["Transport: unable to send"], ["Failed to", "switch model"], ["SessionCommandRefused"],
    ["UnknownClientSetting"], ["newRouterTag"], ["this-mac"], ["ses_daily_0123"],
    ["01938a3e-7c2d-7a11-", "8b22-334455667741"],
  ]) {
    expect(() => checkInterfaceWords([title, row(""), row("Earlier text."), ...body.map(row)], "body")).toThrow("body");
  }
  checkInterfaceWords([title, row(""), row("The agent refused the change."), row("It keeps Sonnet 4.")], "clean");
});

test("approval headings and notices are checked without treating tool input as UI", () => {
  const dialog = (row: string) => ["  Approval 1/2 · run a command", "  The agent asks:", "  "+row, "  ──────────────────────────────────────", "  [d] Decline"];
  for (const row of ["Field: │ toolCallId", "│ Error: UnexpectedStatus", "│ agentRefused", "│ 409", "Tool: │ readFile", "Line 404 · │ file", "image · 503 B · │ name"]) {
    checkInterfaceWords(dialog(row), "tool");
  }
  for (const row of ["Claude asks: Run the test suite","Approvals unavailable","Requests not readable","This Mac's Switchboard is too old to show this request.","Update it, or answer on the web."]) checkInterfaceWords([row],"clean");
  for (const row of ["Claude asks: ProviderToolRequest","Claude asks: notShown","Approvals unavailable: UnexpectedStatus","Approval 1/2 · switchMode"]) {
    expect(() => checkInterfaceWords([row],"approval")).toThrow("approval");
  }
  expect(() => checkInterfaceWords(dialog("Tool: ProviderToolRequest"),"label")).toThrow("label");
  expect(() => checkInterfaceWords(dialog("│ data  ┃  Transport: notShown   x  ┃"), "overlap")).toThrow("overlap");
});

test("the tool outcome is prose while the raw queue code remains forbidden", () => {
  checkInterfaceWords(["  ┃  $ Bash · Terminal", "  ┃  Stopped"], "tool");
  expect(() => checkInterfaceWords(["  ┃  Stopped"], "control")).toThrow();
  expect(() => checkInterfaceWords(["  ┃  stopped"], "raw")).toThrow();
});
