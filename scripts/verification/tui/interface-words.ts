import assert from "node:assert/strict";
import { approvalLabel, dialogRows } from "./approval-dialog-rows.ts";

// A transcript may legitimately contain protocol documentation and status codes.
// Only inspect text belonging to controls, the queue and framed error notices.
const codes = [
  "providerToolRequest", "notShown", "providerApproval", "providerQuestion",
  "requestIdConflict",
  "requestRetired",
  "requestExpired",
  "outOfOrder",
  "stateExpired",
  "sessionStateChanged",
  "noRunningTurn",
  "turnRunning",
  "turnEnded",
  "turnAlreadyEnded",
  "steerUnsupported",
  "queueFull",
  "versionMismatch",
  "recordingBehind",
  "stopNotSettled",
  "permissionWithdrawn",
  "forkUnsupported",
  "forkUnavailable",
  "forkRefused",
  "compactUnsupported",
  "sessionClosed",
  "sessionArchived",
  "sessionEnded",
  "rewindUnsupported",
  "emptyTitle",
  "agentRenameUnsupported",
  "contentUnsupported",
  "promptTooLarge",
  "stageRetired",
  "stageMismatch",
  "historyNotRestored",
  "bodyHashMismatch",
  "unknownEntry",
  "stopSettling",
  "centralUnavailable",
  "textUnreadable",
  "stopped",
  "restarted",
  "agentGone",
  "confirmNeeded",
  "behindHeld",
  "textDamaged",
  "senderMayNotDrive",
  "mayHaveBeenSent",
  "agentCannot",
  "needsApproval",
  "notOffered",
  "agentRefused",
  "notKnown",
  "notOwner",
  "notDriver",
  "notLoaded",
  "noCatalogue",
  "folderMissing",
  "machineOffline",
  "creatorNotAllowed",
  "authenticationRequired",
  "callerMismatch",
  "workspaceRequired",
  "workspaceNotFound",
  "workspaceNotActive",
  "workspaceNotAllowed",
  "crossWorkspaceDelegateDenied",
  "machineOwnerNotMember",
  "parentNotActive",
  "parentIsDelegate",
  "fullAccessForbidden",
  "machineDoesNotHandleCreate",
  "unsupportedProgram",
  "executionFailed",
  "capabilityUnavailable",
  "operationConflict",
  "invalidArguments",
  "sideChatUnsupported",
  "beingDelivered",
  "notOpen", "olderRouter", "tooManyStages", "tooManyCommands", "emptyPrompt", "noRoom", "inlineSized", "badRequest", "alreadySettled", "conflictingContent", "alreadyPlaced"
];
const wholeCodes = new Set(codes.map((code) => code.toLowerCase()));
const names = codes.filter((code) => /[a-z][A-Z]/.test(code));
const leaked = new RegExp(
  String.raw`\b(?:${names.join("|")}|SessionCommandRefused|NamedTurnRequired|declared\s+error|UnexpectedStatus)\b|(?<![#\d])\b[45]\d\d\b`, "i",
);

// A right-aligned notice can cover a transcript line mid-word. Read
// only the last pair of borders, starting at the row with the close key.
export function noticeText(lines: readonly string[]): string[] {
  const notices: string[] = [];
  let rows: string[] | undefined;
  let left = 0;
  for (const line of lines) {
    const box = /┃([^┃]*)┃\s*$/.exec(line);
    const body = box?.[1] ?? "";
    const title = /^(.*?)\s+x\s*$/.exec(body);
    if (box && title) {
      left = box.index;
      rows = [(title[1] ?? "").trim()];
      notices.push(rows[0] ?? "");
    } else if (box && rows && Math.abs(left - box.index) <= 2) {
      if (body.trim()) {
        rows.push(body.trim());
        notices[notices.length - 1] = rows.join(" ");
      }
    } else {
      rows = undefined;
    }
  }
  return notices;
}

const internal = /\b(?:Transport:|Failed to\b|this-mac\b|ses_[\w-]+|_tag\b)|\b[A-Za-z]*[a-z][A-Z][A-Za-z0-9]*\b/;
const identifier = /[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}/i;

export function checkInterfaceWords(lines: readonly string[], checkpoint: string): void {
  const title = lines.findIndex((row) => /\bApproval \d+\/\d+/.test(row));
  const heading = lines[title]?.match(/\bApproval \d+\/\d+/)?.[0];
  const body = heading ? dialogRows(lines.join("\n"), heading)?.body : undefined;
  // A toast can cover part of the dialog. Read it before hiding agent rows.
  const controls = noticeText(lines);
  const own = lines.map((line, index) => {
    const row = body?.[index - title - 1];
    if (row !== undefined) {
      const label = approvalLabel(row);
      // A line number and a byte count are data, even when they look like HTTP statuses.
      if (!/^(?:Line \d+ ·|Change \d+ of \d+ ·|(?:image|audio|terminal|resource) · \d+(?:\.\d+)? (?:B|KB|MB)(?: ·)?)$/.test(label)) {
        controls.push(label);
      }
      return "";
    }
    const approval =
      /(?:^|\s)((?:Claude|Codex|Antigravity|Cursor|Agent) asks:|Approvals unavailable:?|Requests not readable|Approval \d+\/\d+)(.*)/.exec(
        line,
      );
    if (approval) controls.push(approval[2] ?? "");
    return line;
  });
  let previous = "";
  for (const line of own) {
    const notice = /(?:[✗×x!]\s*┃|┃\s*[✗×x!]\s+|\b(?:Refused|Error|Failed to send prompt|Not sent|Cancelled)\s*[:·])\s*(.*)/.exec(line);
    if (notice) controls.push(notice[1] ?? "");
    const queue = /(?:\d+ waiting|^\s*\d+\. .*)\s*·\s*(.*)/.exec(line);
    if (queue) controls.push(queue[1] ?? "");
    const text = line.replace(/^[\s│┃]+|[\s│┃]+$/g, "");
    const toolOutcome = text === "Stopped" && /^\$ .+ · Terminal$/.test(previous);
    if (text) previous = text;
    if (!toolOutcome && /^(?:[A-Za-z]+|declared error.*|UnexpectedStatus.*|[45]\d\d)$/.test(text) && /^[\s]*[│┃]/.test(line)) controls.push(text);
  }
  for (const control of controls) {
    const match = leaked.exec(control) ?? internal.exec(control) ?? identifier.exec(control.replaceAll(/\s/g, ""));
    assert(!wholeCodes.has(control.trim().toLowerCase()) && !match, `${checkpoint} shows a code in a control (${match?.[0] ?? control.trim()})`);
  }
}
