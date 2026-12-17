import type { PluginDrivingState, PluginSessionDriving } from "#app/plugins/generated-plugin-contract";

/** The facts about one session's commands the status bar is drawn from. */
export interface SessionDrivingFacts {
  readonly sessionId: string;
  readonly commands: readonly { readonly state: "sending" | "recorded" | "refused" | "notAdmitted" | "unknown" }[];
  /** The stop sent for the running turn and not yet settled as refused, if any. */
  readonly pendingStop: { readonly state: "sending" | "recorded" | "unknown" } | undefined;
  readonly queuedCount: number;
  readonly runningTurnId: string | undefined;
}

/**
 * One session's driving as our plugin shows it, most pressing first (R44, R46, R48): a stop
 * not confirmed, then commands whose fate is unknown, then commands on their way, then the
 * waiting list. A recorded stop is not "stopping": the Router has it and the turn ends by itself.
 */
export function summarizeSessionDriving(facts: SessionDrivingFacts): PluginSessionDriving {
  return {
    sessionId: facts.sessionId,
    state: drivingState(facts),
    ...(facts.runningTurnId === undefined ? {} : { runningTurnId: facts.runningTurnId }),
  };
}

function drivingState(facts: SessionDrivingFacts): PluginDrivingState {
  const stop = facts.pendingStop;
  if (stop !== undefined && stop.state !== "recorded") {
    return { kind: "stopping", message: "Stopping… (not confirmed)" };
  }
  const unknown = facts.commands.filter((command) => command.state === "unknown").length;
  if (unknown > 0) {
    return {
      kind: "mayHaveBeenSent",
      count: unknown,
      message: "May have been sent; not sent again, asked about after a reconnect",
    };
  }
  const sending = facts.commands.filter((command) => command.state === "sending").length;
  if (sending > 0) return { kind: "sending", count: sending };
  if (facts.queuedCount > 0) return { kind: "queued", count: facts.queuedCount };
  return { kind: "idle" };
}
