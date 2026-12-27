import assert from "node:assert/strict";

// A transcript may legitimately contain protocol documentation and status codes.
// Only inspect text belonging to controls, the queue and framed error notices.
const codes = [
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

export function checkInterfaceWords(lines: readonly string[], checkpoint: string): void {
  const controls: string[] = [];
  for (const line of lines) {
    const notice = /(?:[✗×x!]\s*┃|┃\s*[✗×x!]\s+|\b(?:Refused|Error|Failed to send prompt|Not sent|Cancelled)\s*[:·])\s*(.*)/.exec(line);
    if (notice) controls.push(notice[1] ?? "");
    const toast = /┃\s*(.*?)\s+x\s+┃/.exec(line);
    if (toast) controls.push(toast[1] ?? "");
    const queue = /(?:\d+ waiting|^\s*\d+\. .*)\s*·\s*(.*)/.exec(line);
    if (queue) controls.push(queue[1] ?? "");
    const text = line.replace(/^[\s│┃]+|[\s│┃]+$/g, "");
    if (/^(?:[A-Za-z]+|declared error.*|UnexpectedStatus.*|[45]\d\d)$/.test(text) && /^[\s]*[│┃]/.test(line)) controls.push(text);
  }
  for (const control of controls) {
    const match = leaked.exec(control);
    assert(!wholeCodes.has(control.trim().toLowerCase()) && !match, `${checkpoint} shows a code in a control (${match?.[0]})`);
  }
}
