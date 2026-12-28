// Claude recording events 52/55, 118/127, 134/142 and 149/159. The fixture
// publishes Router items only. A real prompt exercises the fixture's lifecycle.
import { readFileSync } from "node:fs";
import type { HistoryFixture } from "./closure-fixtures.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";
import { flatten } from "./slice3-command-driver.ts";

const recording: Pick<HistoryFixture, "turns" | "liveScript"> = JSON.parse(readFileSync(new URL("./live-claude.json", import.meta.url), "utf8"));

export function checkClaudeFrame(raw: string): void {
  const text = flatten(raw);
  adopted(!/Unsupported|model not known|·\s*·/i.test(text), "placeholder in transcript");
  adopted(!raw.split("\n").some((row) => /^[^\p{L}\p{N}]*tool[^\p{L}\p{N}]*$/iu.test(row)), "bare tool row");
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
    // Require the marker in the recorded output block, separate from the command.
    const output = call.split("console").at(-1) ?? "";
    const line = command === "ALLOWED-707" ? "L01" : "STEP7_LINE_01";
    adopted(call.includes("console") && output.includes(line) && output.includes("STEP7-ALLOW-OK"), "allowed output missing");
  }
}

export const liveClaudeJourneys: readonly Scenario[] = (["120x36", "80x30", "48x24"] as const).map((grid): Scenario => {
  const name = "live-claude-" + grid;
  const calls = ["ALLOWED-707", "STEP7_LINE_01", "sleep 15", "DECLINED-708"];
  return {
    name,
    outcomes: {
      [name + ".pending"]: "The waiting call shows Bash and Terminal",
      ...Object.fromEntries(calls.map((command, index) => [name + ".call-" + index, command + " shows its command and result"])),
      [name + ".ready"]: "The recorded answer ends with Ready",
    },
    async run(rig, cases) {
      // Publish the result before the next call so both fit at 48 columns.
      const liveScript = recording.liveScript.flatMap((batch, index) =>
        index + 1 === calls.length ? [batch] : [batch.slice(0, 2), batch.slice(2)],
      );
      const file = rig.writeFixture("live-claude.json", { ...recording, liveScript });
      await rig.startGateway(["--fixture-file", file, ...twoSessions]);
      const screen = await rig.openScreen("ui", grid);
      await screen.pickSession(primaryTitle);
      const pending = await screen.visible("pending", "Terminal");
      await rig.capture(screen, name + "-pending", true);
      await cases.check(name + ".pending", () => {
        checkClaudeFrame(pending);
        adopted(flatten(pending).includes("Bash · Terminal"), "missing Bash · Terminal");
      });
      await screen.type("Replay Claude");
      screen.send("Enter");
      await screen.visible("prompt-running", "Running");
      for (const [index, command] of calls.entries()) {
        await rig.publish();
        const frame = await screen.observe("call-" + index, (flat) => {
          const text = flat.replace(/\s/g, "");
          return text.includes(command.replace(/\s/g, "")) &&
            (index === 3 ? text.includes("refusedagain") : !text.includes("Bash·Terminal"));
        });
        await rig.capture(screen, name + "-call-" + index, true);
        await cases.check(name + ".call-" + index, async () => {
          if (index + 1 < calls.length) {
            await rig.publish();
            const next = await screen.visible("pending-" + (index + 1), "Bash · Terminal");
            checkClaudeFrame(next);
          }
          checkClaudeResult(frame, command, index >= 2);
        });
      }
      await cases.check(name + ".ready", async () => {
        // The running spinner never settles. Keep its frame as a finding
        // when the stand-in cannot report the end of a turn yet.
        try {
          await screen.visible("after-answer", "Ready");
        } catch (error) {
          if (!(error instanceof Error && error.message === "Timed out waiting for after-answer" &&
            screen.flat().includes("Running"))) throw error;
        }
        const last = screen.raw();
        await rig.capture(screen, name + "-after-answer", true);
        checkClaudeFrame(last);
        adopted(/\bReady\b/.test(last) && !/\bRunning\b/.test(last), "answer did not return to Ready");
      });
      await screen.exitCleanly();
    },
  };
});
