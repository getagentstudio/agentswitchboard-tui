import { driverNow } from "./driver-clock.ts";
import { shownForDecision, dialogRows } from "./approval-dialog-rows.ts";
import { primarySession } from "./gateway-tool-client.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { decidedWith } from "./received-option.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";
import type { AdoptedTuiGrid } from "./wterm-terminal-core.ts";

const expectedStart = [
  "The agent asks:",
  "│ Update the sample",
  "Tool: │ run_command",
  "Input:",
  "Field: │ command",
  "│   check sample",
  "Field: │ args",
  '│   ["a b",true]',
  "Field: │ count",
  "│   9007199254740993",
];

export function showsToolFields(raw: string, heading: string): boolean {
  const rows = dialogRows(raw, heading)?.body;
  return rows !== undefined && expectedStart.every((line, index) => rows[index] === line);
}

function toolRequestJourney(grid: AdoptedTuiGrid): Scenario {
  const check = `whole-request-${grid}`;
  return {
    name: check,
    outcomes: {
      [check]: "Decline immediately, read the next request through its last attachment before allowing, and leave an unknown request unanswered",
    },
    async run(rig, cases) {
      await rig.startGateway([...twoSessions, "--tool-requests-fixture"]);
      const screen = await rig.openScreen("ui", grid);
      await screen.pickSession(primaryTitle);
      await screen.visible("waiting", "Review requests");
      screen.tap("Review requests");
      await cases.check(check, async () => {
        const decision = { target: primarySession, offered: [255, 17] };
        await screen.observe("first", (flat, raw) =>
          flat.includes("Decline") && flat.includes("more below") &&
          showsToolFields(raw, "Approval 1/3"));
        await rig.capture(screen, "start");
        let offset = rig.gatewayLog().length;
        await screen.observe("read-first", shownForDecision("Approval 1/3", driverNow));
        screen.tap("Decline");
        screen.send("Enter");
        await decidedWith(rig, offset, {
          ...decision, requestId: "01938a3e-7c2d-7a11-8b22-3344556678d1", optionId: 17,
        });
        const heading = "Approval 1/2";
        await screen.observe("declined", (flat, raw) =>
          flat.includes("run a command") && showsToolFields(raw, heading));
        await rig.capture(screen, "declined");
        offset = rig.gatewayLog().length;
        for (let page = 1; ; page++) {
          const shown = dialogRows(screen.raw(), heading);
          adopted(shown !== undefined, "missing request divider");
          if (!shown.below) break;
          adopted(screen.flat().includes("Allow once ·"), "early Allow");
          screen.tap("Allow once");
          screen.send("Enter");
          screen.send("PageDown");
          await screen.observe(`read-${page}`, (_flat, raw) =>
            (dialogRows(raw, heading)?.below ?? shown.below) < shown.below);
          if (page === 1) {
            adopted(screen.flat().includes("old line"), "missing old text");
            await rig.capture(screen, "middle");
          }
        }
        await screen.observe("end", (flat, raw) =>
          flat.includes("new.txt") && flat.includes("extra") &&
          raw.includes("Line 42 · │ sample.txt") && raw.includes("image · 1.5 MB · │ shot.png"));
        await rig.capture(screen, "end");
        adopted(!rig.gatewayLog().slice(offset).includes("approval_decide"), "premature decision");
        await screen.observe("read-second", shownForDecision(heading, driverNow));
        screen.tap("Allow once");
        screen.send("Enter");
        await decidedWith(rig, offset, {
          ...decision, requestId: "01938a3e-7c2d-7a11-8b22-3344556678d2", optionId: 255,
        });
        await screen.visible("allowed", "Approval 1/1", "too old", "answer on the web.");
        await rig.capture(screen, "allowed");
        offset = rig.gatewayLog().length;
        for (const key of ["a", "w", "d", "r"]) screen.send("-l", key);
        await rig.capture(screen, "not-shown");
        adopted(!/\[[awdr]\]/.test(screen.flat()), "unknown request offers a decision");
        screen.send("Escape");
        await screen.gone("closed", "too old");
        adopted(!rig.gatewayLog().slice(offset).includes("approval_decide"), "unknown request decided");
        await screen.visible("letters-stay-text", "awdr");
        // A terminal reads Escape and Ctrl+C in one burst as a single key.
        await screen.settle("window-settled");
        screen.send("C-c");
        await screen.gone("text-cleared", "awdr");
      });
      await screen.exitCleanly();
    },
  };
}

export const toolRequestJourneys = (["48x24", "80x30", "120x36"] as const).map(toolRequestJourney);
