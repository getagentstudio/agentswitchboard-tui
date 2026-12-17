import { sanitizeTerminalText } from "../../session/terminal-text-sanitizer.ts";
import type {
  PluginApprovalState,
  PluginLinkState,
  PluginSessionDriving,
} from "../generated-plugin-contract.ts";

/** The words of our plugin's status bar: the link, approvals and the screen's driving. */

function formatAsOf(asOfMs: number): string {
  const date = new Date(asOfMs);
  if (Number.isNaN(date.getTime())) return String(asOfMs);
  return date.toISOString().slice(11, 19);
}

function linkStatus(link: PluginLinkState): string {
  switch (link.kind) {
    case "connected":
      return "Link: connected";
    case "reconnecting":
      return `Link: reconnecting (as of ${formatAsOf(link.asOfMs)})`;
    case "catchingUp":
      return `Link: catching up (as of ${formatAsOf(link.asOfMs)})`;
    case "lost":
      return `Link: lost — ${link.reason} (as of ${formatAsOf(link.asOfMs)})`;
  }
}

function approvalStatus(approval: PluginApprovalState): string {
  switch (approval.kind) {
    case "none":
      return "";
    case "unavailable":
      return `Approvals: unavailable (${approval.reason})`;
    case "waitingApproval":
      return approval.message || "waiting for an approval; answer it in Central";
    case "waitingQuestion":
      return approval.message || "waiting for a question; answer it in Central";
  }
}

/** The driving text of the status bar (R44, R46, R48); empty when nothing is pending. */
export function formatDrivingStatusLine(
  driving: PluginSessionDriving | undefined,
  pressHint: string | undefined,
): string {
  const state = driving?.state;
  const stateText = ((): string => {
    switch (state?.kind) {
      case undefined:
      case "idle":
        return "";
      case "sending":
        return state.count > 1 ? `Sending… (${state.count})` : "Sending…";
      case "mayHaveBeenSent":
        return `May have been sent (${state.count})`;
      case "stopping":
        return state.message;
      case "queued":
        return `Queued (${state.count})`;
    }
  })();
  return sanitizeTerminalText([stateText, pressHint ?? ""].filter((piece) => piece.length > 0).join(" | "), { singleLine: true });
}

export function formatLinkStatusLine(link: PluginLinkState): string {
  return sanitizeTerminalText(linkStatus(link), { singleLine: true });
}

export function formatApprovalStatusLine(approval: PluginApprovalState): string {
  return sanitizeTerminalText(approvalStatus(approval), { singleLine: true });
}
