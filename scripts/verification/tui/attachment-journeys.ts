// Signed native attachment journeys, isolated from the host pasteboard.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { fixtureOf, numberedHistory } from "./closure-fixtures.ts";
import { onePixelPng } from "./daily-bounds-journeys.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";
import type { AdoptedTuiGrid } from "./wterm-terminal-core.ts";

const captions = {
  "file-png": "Paste a PNG path and send a prompt.",
  "file-clipboard": "Exercise Ctrl+V with the pasteboard isolated, then supply a picture by terminal paste.",
  "file-pdf": "Send a PDF with text.",
  "file-pair": "Send text with an image and a PDF in one command.",
  "file-large": "Reject a 9.4 MB picture against an agent limit of 5 MB.",
  "file-type": "Reject an unsupported AVIF before upload.",
  "file-refused": "The agent cannot take an image. The draft and chip remain.",
  "file-older": "The session runs on an older Router. Explain how to update.",
  "file-load": "An agent not yet loaded still receives the upload.",
  "file-retry": "Lose the finalize reply. Recover the same file without a second append.",
  "file-cut": "The stage disappears while appending. The text and chip remain.",
  "file-escape": "Cancel a held upload with Escape.",
  "file-ctrl-c": "Cancel a held upload with Ctrl+C.",
  "file-return": "Take back a queued file and remove it without discarding the text.",
  "file-expiry": "After ten minutes the file has expired and the text remains.",
};
export const attachmentCaptions = Object.entries(captions);
const scripts = new Map([
  ["file-load","uploadNotLoaded"], ["file-retry","lostFinalize"], ["file-cut","uploadCutOff"],
  ["file-escape","uploadPaused"], ["file-ctrl-c","uploadPaused"], ["file-large","uploadLimit"],
  ["file-refused","attachmentRefused"], ["file-older","legacy"],
]);
const failures = new Map([
  ["file-large","9.4 MB"], ["file-type","Only images and PDF"], ["file-refused","can't do that"],
  ["file-older","is older"], ["file-cut","cut off"],
]);

function scenario(state: string, caption: string, grid: AdoptedTuiGrid): Scenario {
  const id = "C3." + state + "." + grid;
  return {
    name: state + "-" + grid,
    outcomes: { [id]: caption },
    async run(rig, cases): Promise<void> {
      const fixture = rig.writeFixture("fixture.json", {
        ...fixtureOf(numberedHistory(20)), clientScenario: scripts.get(state) ?? "standard",
      });
      await rig.startGateway(["--fixture-file",fixture,...twoSessions]);
      const screen = await rig.openScreen("ui",grid);
      await screen.pickSession(primaryTitle);
      await screen.visible("attached","Message #20","Claude · Code");
      await cases.check(id, async (): Promise<void> => {
        const png = Buffer.from(onePixelPng,"base64");
        const file = (name: string, data: Uint8Array): void => {
          const path = join(rig.evidence,name);
          writeFileSync(path,data,{ mode: 0o600, flag: "wx" });
          screen.paste(path);
        };
        if (state === "file-clipboard") {
          screen.send("C-v");
          await screen.settle("isolated-clipboard");
        }
        const chips: string[] = [];
        if (state !== "file-pdf") {
          const large = state === "file-large";
          const bytes = large ? Buffer.alloc(9_400_000) : png;
          if (large) bytes.set(png);
          file(state === "file-type" ? "sample.avif" : "sample.png",bytes);
          chips.push("[Image 1]");
          await screen.visible("image",...chips);
        }
        if (state === "file-pdf" || state === "file-pair") {
          file("paper.pdf",Buffer.from("%PDF-1.4\n%%EOF\n"));
          chips.push("[PDF 1]");
          await screen.visible("document",...chips);
        }
        await screen.type("describe");
        await screen.visible("draft","describe",...chips);
        const offset = rig.gatewayLog().length;
        const calls = (): string => rig.gatewayLog().slice(offset);
        const queued = state === "file-return" || state === "file-expiry";
        if (queued) screen.send("C-x","Enter");
        else screen.send("Enter");
        const failure = failures.get(state);
        if (failure !== undefined) {
          await screen.visible("refusal",failure,"describe",...chips);
          if (state === "file-large") adopted(screen.flat().includes("5 MB"),"agent size missing");
          adopted(!calls().includes("session_command_submit"),"refused upload sent a prompt");
          if (state !== "file-cut") adopted(!calls().includes("session_attachment_begin"),"preflight sent a file");
        } else if (state === "file-escape" || state === "file-ctrl-c") {
          await screen.visible("uploading","Uploading","describe",...chips);
          await rig.logged("append",offset,/session_attachment_append/);
          screen.send(state === "file-escape" ? "Escape" : "C-c");
          await rig.logged("cancel",offset,/session_attachment_cancel/);
          await screen.visible("cancelled","Upload cancelled","describe",...chips);
          adopted(!calls().includes("session_command_submit"),"cancelled upload sent a prompt");
        } else {
          await rig.logged("sent",offset,queued ? /action=queuePrompt/ : /action=autoPrompt/);
          adopted((calls().match(/session_command_submit/g) ?? []).length === 1,"expected one command");
          adopted((calls().match(/session_attachment_append/g) ?? []).length === chips.length,"unexpected repeated or missing pieces");
          if (state === "file-retry") adopted((calls().match(/session_attachment_begin/g) ?? []).length === 2,"lost answer was not retried");
          if (queued) {
            await screen.visible("waiting","1 waiting");
            await screen.command("Pull back queued prompt");
            await screen.visible("returned","1 file: sample.png","describe","F4");
            if (state === "file-expiry") {
              await screen.observe("expired", flat => flat.includes("files have expired") && flat.includes("describe"), 620_000);
            }
          } else {
            await screen.visible("recorded","describe",...(state === "file-pdf" ? [] : ["[file: sample.png]"]),
              ...(["file-pdf","file-pair"].includes(state) ? ["[file: paper.pdf]"] : []));
          }
        }
        await rig.capture(screen,state,true);
        if (queued) {
          screen.send("F4");
          await screen.gone("removed","1 file:","files have expired");
          await screen.visible("text-kept","describe");
        }
      });
      await screen.exitCleanly();
    },
  };
}
export const attachmentJourneys = attachmentCaptions.flatMap(([state, caption]) =>
  (["48x24","80x30","120x36"] as const).map(grid => scenario(state,caption,grid)),
);
