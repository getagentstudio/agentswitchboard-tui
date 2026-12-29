import { commands } from "./command-titles.ts";
// Signed native attachment journeys, isolated from the host pasteboard.
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import { fixtureOf, numberedHistory } from "./closure-fixtures.ts";
import { onePixelPng } from "./daily-bounds-journeys.ts";
import { callGatewayTool, jsonObject, primarySession } from "./gateway-tool-client.ts";
import { adopted, type Scenario } from "./journey-case-recorder.ts";
import { primaryTitle, twoSessions } from "./stage1-journeys.ts";
import type { AdoptedTuiGrid } from "./wterm-terminal-core.ts";

const captions = {
  "file-home": "Start from Home with a screenshot. Send it with the first prompt in one new session.",
  "file-home-refused": "Keep the refused screenshot and text on Home. Retry without creating a second session.",
  "file-png": "Paste a PNG path and send a prompt.",
  "file-clipboard": "Exercise Ctrl+V with the pasteboard isolated, then supply a picture by terminal paste.",
  "file-pdf": "Send a PDF with text to Antigravity.",
  "file-pdf-refused": "On another Mac, Claude explains how to reference the PDF. Keep the draft without a chip or a local path.",
  "file-pair": "Send text with an image and a PDF to Antigravity in one command.",
  "file-home-large": "Refuse an oversized path on Home and send the unchanged first prompt.",
  "file-large": "Reject a picture larger than the agent's advertised limit.",
  "file-type": "Reject an unsupported AVIF before upload.",
  "file-refused": "The agent refuses the image on paste. Enter still sends the text.",
  "file-older": "The session runs on an older Router. Explain how to update.",
  "file-load": "An agent not yet loaded still receives the upload.",
  "file-retry": "Lose the finalize reply. Recover the same file without a second append.",
  "file-cut": "The stage disappears while appending. The text and chip remain.",
  "file-escape": "Cancel a held upload with Escape.",
  "file-ctrl-c": "Cancel a held upload with Ctrl+C.",
  "file-return": "Take back a queued file and remove it without discarding the text.",
  "file-expiry": "Take back an already expired file and keep the text.",
};
export const attachmentCaptions = Object.entries(captions);
const scripts = new Map([
  ["file-load","uploadNotLoaded"], ["file-retry","lostFinalize"], ["file-cut","uploadCutOff"],
  ["file-escape","uploadPaused"], ["file-ctrl-c","uploadPaused"], ["file-pdf","antigravity"], ["file-pair","antigravity"],
  ["file-home-refused","attachmentRefused"], ["file-expiry","expiredReturn"],
  ["file-refused","attachmentRefused"], ["file-older","legacy"],
]);
const refused = "Claude can't take \"sample.png\".";
const pdfAdvice = "Claude can't take PDFs as attachments. Write the file's path in the prompt, and Claude reads it.";
const failures = new Map([
  ["file-pdf-refused",pdfAdvice], ["file-type","Only images and PDF"], ["file-refused",refused], ["file-home-refused",refused],
  ["file-older","is older"], ["file-cut","cut off"],
]);

function megabytes(bytes: number): string {
  return Math.round(bytes / 100_000) / 10 + " MB";
}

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
      const title = state === "file-older" ? "Claude"
        : scripts.get(state) === "antigravity" ? "Antigravity · Code" : "Claude · Code";
      await screen.visible("attached","Message #20",title);
      const home = state === "file-home" || state === "file-home-refused" || state === "file-home-large";
      if (home) {
        screen.send("C-x","n");
        await screen.gone("home","Message #20");
        await screen.visible("start-ready","Claude · Auto");
        await screen.settle("home-location-settled");
        adopted(!screen.flat().includes("on another Mac"),"Home showed retired remote label");
      }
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
        if (["file-large", "file-home-large", "file-pdf-refused", "file-type", "file-refused"].includes(state)) {
          await screen.type("describe");
          await screen.visible("draft", "describe");
          const offset = rig.gatewayLog().length;
          const reasons: string[] = [];
          if (state === "file-large" || state === "file-home-large") {
            const { content } = await callGatewayTool(rig.socket, "session_capabilities", {target: primarySession});
            const limit = jsonObject(content?.attachments, "attachment limits").maxBytes;
            if (limit !== 10 * 1024 * 1024) throw new Error("Expected the fixture to offer 10 MiB");
            const bytes = Buffer.alloc(limit + 1_000_000);
            bytes.set(png);
            reasons.push(megabytes(bytes.length), megabytes(limit));
            file("sample.png", bytes);
          } else {
            const reason = failures.get(state);
            if (!reason) throw new Error("Missing paste refusal");
            reasons.push(reason);
            if (state === "file-pdf-refused") file("paper.pdf", Buffer.from("%PDF-1.4\n%%EOF\n"));
            else file(state === "file-type" ? "sample.avif" : "sample.png", png);
          }
          await screen.visible("refused-paste", "describe", ...reasons);
          const refusal = await screen.settle("paste-refusal-settled");
          adopted(refusal.includes("describe"), "refusal lost the draft");
          adopted(!/\[(PDF|Image) 1\]|paper\.pdf/.test(refusal), "refusal changed the draft");
          await rig.capture(screen, state, true);
          screen.send("Enter");
          await rig.logged("text submitted", offset, /action=autoPrompt/);
          const calls = rig.gatewayLog().slice(offset);
          adopted(!calls.includes("session_attachment_begin"), "preflight uploaded a refused file");
          adopted((calls.match(/action=autoPrompt/g) ?? []).length === 1, "expected one text prompt");
          return;
        }
        const chips: string[] = [];
        const pdfOnly = state === "file-pdf";
        if (!pdfOnly) {
          file("sample.png", png);
          chips.push("[Image 1]");
          await screen.visible("image",...chips);
        }
        if (pdfOnly || state === "file-pair") {
          file("paper.pdf",Buffer.from("%PDF-1.4\n%%EOF\n"));
          chips.push("[PDF 1]");
          await screen.visible("document", ...chips);
        }
        await screen.type("describe");
        await screen.visible("draft","describe",...chips);
        const offset = rig.gatewayLog().length;
        const calls = (): string => rig.gatewayLog().slice(offset);
        const queued = state === "file-return" || state === "file-expiry";
        if (queued) screen.send("C-x","Enter");
        else screen.send("Enter");
        const failure = failures.get(state);
        const reasons = failure ? [failure] : undefined;
        if (reasons) {
          await screen.visible("refusal", "Not sent", ...reasons, "describe", ...chips);
          if (home) {
            await screen.visible("home-draft","Claude · Auto","describe",...chips);
            const retry = rig.gatewayLog().length;
            screen.send("Enter");
            await rig.logged("retry in the same session",retry,/tool=session_capabilities/);
            await screen.visible("refusal-again","Not sent",...reasons,"describe",...chips);
          }
          await screen.settle("upload-refusal-settled");
          adopted(!calls().includes("session_command_submit"),"refused upload sent a prompt");
          if (state !== "file-cut") adopted(!calls().includes("session_attachment_begin"),"preflight sent a file");
        } else if (state === "file-escape" || state === "file-ctrl-c") {
          await screen.visible("uploading","Uploading","describe",...chips);
          await rig.logged("append",offset,/session_attachment_append/);
          screen.send(state === "file-escape" ? "Escape" : "C-c");
          await rig.logged("cancel",offset,/session_attachment_cancel/);
          await screen.visible("cancelled","Cancelled","Upload cancelled","describe",...chips);
          await screen.settle("upload-cancellation-settled");
          adopted(!calls().includes("session_command_submit"),"cancelled upload sent a prompt");
        } else {
          await rig.logged("sent",offset,queued ? /action=queuePrompt/ : /action=autoPrompt/);
          adopted((calls().match(/session_command_submit/g) ?? []).length === 1,"expected one command");
          adopted((calls().match(/session_attachment_append/g) ?? []).length === chips.length,"unexpected repeated or missing pieces");
          if (state === "file-retry") adopted((calls().match(/session_attachment_begin/g) ?? []).length === 2,"lost answer was not retried");
          if (queued) {
            await screen.visible("waiting","1 waiting");
            await screen.command(commands.pull);
            if (state === "file-expiry") {
              await screen.visible("expired","files have expired","describe");
            } else {
              await screen.visible("returned","1 file: sample.png","describe");
            }
          } else {
            await screen.visible("recorded","describe",...(state === "file-pdf" ? [] : ["[file: sample.png]"]),
              ...(["file-pdf","file-pair"].includes(state) ? ["[file: paper.pdf]"] : []));
          }
        }
        if (home) {
          adopted((calls().match(/tool=session_create\b/g) ?? []).length === 1,"expected exactly one creation");
          if (!failure) {
            const steps = calls().match(/tool=session_(?:create|attachment_begin|attachment_append|attachment_finalize|command_submit)\b/g);
            adopted(steps?.join(" ") === "tool=session_create tool=session_attachment_begin tool=session_attachment_append tool=session_attachment_finalize tool=session_command_submit",
              "expected creation, one complete upload and one prompt, in order");
          }
        }
        await rig.capture(screen,state,true);
        if (queued) {
          screen.send("C-p");
          await screen.type("Remove attachments");
          await screen.observe("remove-palette", (flat) => flat.split("Remove attachments").length > 2);
          screen.send("Enter");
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
