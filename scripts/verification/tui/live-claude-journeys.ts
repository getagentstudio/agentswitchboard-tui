// Events 52/55, 118/127, 134/142 and 149/159, with the v2 second opening
// reconstructed from each final shell action before output is published.
import { readFileSync } from "node:fs";
import type { HistoryFixture } from "./closure-fixtures.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";
import { flatten } from "./slice3-command-driver.ts";

const recording: Pick<HistoryFixture, "turns" | "liveScript"> = JSON.parse(readFileSync(new URL("./live-claude.json", import.meta.url), "utf8"));

export function checkClaudeFrame(raw: string): void {
  adopted(!raw.includes("currentValue") && !raw.includes('[{"'), "raw settings in transcript");
  adopted(!raw.includes("```"), "raw Markdown fence in transcript");
  const text = flatten(raw);
  adopted(!/Unsupported|model not known|·\s*·/i.test(text), "placeholder in transcript");
  adopted(!raw.split("\n").some((row) => /^[^\p{L}\p{N}]*tool[^\p{L}\p{N}]*$/iu.test(row)), "bare tool row");
}

export function showsClaudePreview(raw: string, command: string): boolean {
  const rows = raw.split("\n");
  return rows.some(
    (row, index) =>
      row.includes(command) &&
      !row.includes("$ ") &&
      (row.includes("…") || /^\s*┃\s+.*…/.test(rows[index + 1] ?? "")),
  );
}

export function showsClaudeReady(raw: string): boolean {
  return !/\besc interrupt\b|\bRunning\b|\bReady\b/.test(raw);
}

function hasAllowedOutput(rows: readonly string[], lastCommand: number, line: string): boolean {
  if (lastCommand < 0) return false;
  return rows.some(
    (row, index) =>
      index > lastCommand &&
      ((row === line && rows[index + 1] === "STEP7-ALLOW-OK") ||
        (row + (rows[index + 1] ?? "") === line && rows[index + 2] === "STEP7-ALLOW-OK")),
  );
}

export function claudeResultVisible(raw: string, command: string, refused: boolean): boolean {
  const text = flatten(raw).replace(/\s/g, "");
  const start = command === "ALLOWED-707" ? "$echoL01" : "$sh-c";
  const call = text.slice(text.lastIndexOf(start));
  const at = call.indexOf(command.replace(/\s/g, ""));
  if (!call.startsWith(start) || at < 0) return false;
  const result = call.slice(at);
  if (refused) return result.includes("Userrefusedpermissiontoruntool") &&
    (command !== "DECLINED-708" || result.includes("refusedagain"));
  const rows = raw.split("\n").map(flatten);
  const lastCommand = rows.findLastIndex((row) => row.startsWith("$ "));
  const line = command === "ALLOWED-707" ? "L01" : "STEP7_LINE_01_VERIFICATION_PADDING_TEXT";
  return hasAllowedOutput(rows, lastCommand, line);
}

export function checkClaudeResult(raw: string, command: string, refused: boolean): void {
  checkClaudeFrame(raw);
  // A soft wrap may bisect a command or an output token on the narrow grid.
  const text = flatten(raw).replace(/\s/g, "");
  const start = command === "ALLOWED-707" ? "$echoL01" : "$sh-c";
  const call = text.slice(text.lastIndexOf(start));
  adopted(call.startsWith(start) && call.includes(command.replace(/\s/g, "")), "command missing: " + command);
  if (refused) {
    adopted(call.includes("Userrefusedpermissiontoruntool"), "refusal missing");
  } else {
    // Both markers also occur in the command. Require separate output rows.
    const rows = raw.split("\n").map(flatten);
    const line = command === "ALLOWED-707" ? "L01" : "STEP7_LINE_01_VERIFICATION_PADDING_TEXT";
    const lastCommand = rows.findLastIndex((row) => row.startsWith("$ "));
    adopted(hasAllowedOutput(rows, lastCommand, line), "allowed output missing");
  }
}

export const liveClaudeJourneys: readonly Scenario[] = (["120x36", "80x30", "48x24"] as const).map((grid): Scenario => {
  const name = "live-claude-" + grid;
  const calls = ["ALLOWED-707", "STEP7_LINE_01", "sleep 15", "DECLINED-708"];
  return {
    name,
    outcomes: {
      [name + ".pending"]: "The idle page shows Stopped before the observed turn starts",
      ...Object.fromEntries(calls.map((command, index) => [name + ".call-" + index, command + " shows its command and result"])),
      [name + ".ready"]: "The recorded answer returns to the quiet idle state",
    },
    async run(rig, cases) {
      // Publish the result before the next call so both fit at 48 columns.
      const liveScript = recording.liveScript.flatMap((batch, index) =>
        index + 1 === calls.length
          ? [batch.slice(0, 1), [...batch.slice(1), { kind: "finishPrompt" }]]
          : [batch.slice(0, 1), batch.slice(1, 3), [
              ...(index === 0 ? [{kind:"turnChanged",state:"running",turnId:"turn-1"}] : []),
              ...batch.slice(3),
            ]],
      );
      const file = rig.writeFixture("live-claude.json", { ...recording, liveScript: [[{kind:"turnChanged",state:"running",turnId:"turn-0"}], ...liveScript] });
      await rig.startGateway(["--fixture-file", file, ...twoSessions]);
      const screen = await rig.openScreen("ui", grid);
      await screen.pickSession(primaryTitle);
      await screen.visible("loaded", "Run this exact bash command");
      await screen.expandTools("medium");
      await screen.visible("pending", "Stopped");
      const pending = await screen.settle("pending-settled");
      adopted(pending.includes("Stopped") && showsClaudeReady(pending), "the idle tool state disappeared");
      await rig.capture(screen, name + "-pending", true);
      await cases.check(name + ".pending", () => {
        checkClaudeFrame(pending);
        adopted(!flatten(pending).includes("Running"), "spinner after turn end");
      });
      await screen.type("Replay Claude");
      screen.send("Enter");
      await screen.visible("prompt-running", "esc interrupt");
      await rig.publish();
      await screen.visible("observed-bash", "Bash · Terminal");
      await screen.gone("active-tool", "Stopped");
      for (const [index, command] of calls.entries()) {
        await rig.publish();
        const preview = await screen.observe("preview-" + index, (_, raw) => showsClaudePreview(raw, command));
        await rig.capture(screen, name + "-preview-" + index, true);
        await rig.publish();
        const frame = await screen.observe("call-" + index, (_, raw) => claudeResultVisible(raw, command, index >= 2));
        await rig.capture(screen, name + "-call-" + index, true);
        await cases.check(name + ".call-" + index, async () => {
          if (index + 1 < calls.length) {
            await rig.publish();
            const next = await screen.visible("pending-" + (index + 1), "Bash · Terminal", "esc interrupt");
            checkClaudeFrame(next);
            adopted(!flatten(next).includes("Stopped"), "a running call looks stopped");
          }
          checkClaudeFrame(preview);
          checkClaudeResult(frame, command, index >= 2);
        });
      }
      await cases.check(name + ".ready", async () => {
        await screen.gone("after-answer", "esc interrupt");
        const last = await screen.settle("answer-settled");
        await rig.capture(screen, name + "-after-answer", true);
        checkClaudeFrame(last);
        adopted(showsClaudeReady(last), "answer did not return to quiet idle");
      });
      await screen.exitCleanly();
    },
  };
});
