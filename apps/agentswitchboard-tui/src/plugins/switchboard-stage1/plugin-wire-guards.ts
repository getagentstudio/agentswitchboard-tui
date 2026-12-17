import type {
  PluginApprovalState,
  PluginDrivingState,
  PluginFocusResponse,
  PluginLinkState,
  PluginSessionDriving,
  PluginStaleEvent,
  PluginStatusResponse,
  PluginWitnessBeginEvent,
  PluginWitnessCheckEvent,
} from "../generated-plugin-contract.ts";

/**
 * Checks for what reaches the plugin over OpenCode's event channel and RPC answers (`R25`): the
 * plugin stays effect-free, so each payload is checked by hand against its generated type.
 */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isStringArray(value: unknown): value is readonly string[] {
  return Array.isArray(value) && value.every((entry) => typeof entry === "string");
}

function isPluginLinkState(value: unknown): value is PluginLinkState {
  if (!isRecord(value) || typeof value.kind !== "string") return false;
  switch (value.kind) {
    case "connected":
      return true;
    case "reconnecting":
    case "catchingUp":
      return typeof value.asOfMs === "number";
    case "lost":
      return typeof value.asOfMs === "number" && typeof value.reason === "string";
    default:
      return false;
  }
}

function isPluginApprovalState(value: unknown): value is PluginApprovalState {
  if (!isRecord(value) || typeof value.kind !== "string") return false;
  switch (value.kind) {
    case "none":
      return true;
    case "unavailable":
      return typeof value.reason === "string";
    case "waitingApproval":
    case "waitingQuestion":
      return typeof value.count === "number" && typeof value.message === "string";
    default:
      return false;
  }
}

function isPluginDrivingState(value: unknown): value is PluginDrivingState {
  if (!isRecord(value) || typeof value.kind !== "string") return false;
  switch (value.kind) {
    case "idle":
      return true;
    case "sending":
    case "queued":
      return typeof value.count === "number";
    case "mayHaveBeenSent":
      return typeof value.count === "number" && typeof value.message === "string";
    case "stopping":
      return typeof value.message === "string";
    default:
      return false;
  }
}

function isPluginSessionDriving(value: unknown): value is PluginSessionDriving {
  return (
    isRecord(value) &&
    typeof value.sessionId === "string" &&
    isPluginDrivingState(value.state) &&
    (value.runningTurnId === undefined || value.runningTurnId === null || typeof value.runningTurnId === "string")
  );
}

export function isPluginStatusResponse(value: unknown): value is PluginStatusResponse {
  return (
    isRecord(value) &&
    isPluginLinkState(value.link) &&
    isPluginApprovalState(value.approval) &&
    isStringArray(value.staleSessionIds) &&
    (value.driving === undefined || value.driving === null || isPluginSessionDriving(value.driving))
  );
}

export function isPluginStaleEvent(value: unknown): value is PluginStaleEvent {
  return (
    isRecord(value) &&
    typeof value.sessionId === "string" &&
    typeof value.reason === "string" &&
    typeof value.refreshNow === "boolean"
  );
}

export function isPluginFocusResponse(value: unknown): value is PluginFocusResponse {
  return (
    isRecord(value) &&
    typeof value.switchNumber === "number" &&
    typeof value.staleReload === "boolean"
  );
}

export function isPluginWitnessBeginEvent(value: unknown): value is PluginWitnessBeginEvent {
  return (
    isRecord(value) &&
    typeof value.groupId === "string" &&
    (value.kind === "first" || value.kind === "older") &&
    typeof value.sessionId === "string" &&
    typeof value.machineId === "string" &&
    typeof value.consumerId === "string" &&
    typeof value.linkId === "string" &&
    typeof value.attachmentId === "string" &&
    typeof value.historyId === "string" &&
    typeof value.generation === "number"
  );
}

export function isPluginWitnessCheckEvent(value: unknown): value is PluginWitnessCheckEvent {
  return (
    isRecord(value) &&
    (value.groupId === undefined || value.groupId === null || typeof value.groupId === "string") &&
    typeof value.markerNonce === "string" &&
    typeof value.sessionId === "string" &&
    typeof value.machineId === "string" &&
    typeof value.consumerId === "string" &&
    typeof value.linkId === "string" &&
    typeof value.attachmentId === "string" &&
    typeof value.historyId === "string" &&
    typeof value.generation === "number" &&
    typeof value.rangeStart === "string" &&
    typeof value.rangeEnd === "string" &&
    typeof value.expectDigest === "string"
  );
}
