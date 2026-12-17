import type { SessionDrivingController } from "#app/driving/session-driving-controller";
import type { CompositionTrace } from "#app/launch/launch-transport";
import type { GatewayPageReader, SessionPublicationGate } from "#app/opencode/publication-gate";
import type { ShimStatusController } from "#app/opencode/shim-status-controller";
import type { AttachmentObservation, SessionAttachment, SessionAttachmentPort } from "#app/session/session-attachment";
import { SessionProjection } from "#app/session/session-projection";

export interface ExtraSessionState {
  readonly sessionId: string;
  attachment: SessionAttachment;
  reader: ReadableStreamDefaultReader<AttachmentObservation>;
  pageReader: GatewayPageReader | undefined;
  projection: SessionProjection;
  readonly gate: SessionPublicationGate;
}

/**
 * The part of the screen's driving a tab's monitor feeds: which turn is running (R46), and, once
 * the tab's observation is back, the status question for commands whose fate is unknown (R43).
 */
export type SessionTurnFollower = Pick<
  SessionDrivingController,
  "noteTurn" | "forgetRunningTurn" | "recheckUnknownCommands"
>;

/** The stale reason for a tab whose live follow moved to the session now on the screen (Gap C). */
export const LIVE_FOLLOW_MOVED = "live-follow-moved";

/**
 * The link holds one live follow (Gap C): observing the session on the screen ends the follow of
 * the one it left with `closed`. That is a handoff, not a lost link. The left session's monitor
 * parks here until the screen returns to it, then opens its observation again.
 *
 * It remembers the session the screen shows, so a return never gets lost: when the screen came
 * back to a session before its monitor read the `closed` of an earlier handoff (a quick A → B → A,
 * or extra tabs opening at launch), that monitor does not park and opens again at once.
 */
export class LiveFollowHandoffs {
  private readonly parked = new Map<string, () => void>();
  private sessionOnScreen: string | undefined;

  // On a shared gateway another pane can take the one live follow. An
  // immediate reopen by both panes would keep evicting the other reader.
  constructor(private readonly sharedGateway = false) {}

  get parkedCount(): number {
    return this.parked.size;
  }

  /** Parks `sessionId`'s monitor; true once the screen is on it, false if aborted. */
  untilReturned(sessionId: string, signal: AbortSignal): Promise<boolean> {
    return new Promise((resolve) => {
      if (signal.aborted) {
        resolve(false);
        return;
      }
      if (!this.sharedGateway && this.sessionOnScreen === sessionId) {
        resolve(true);
        return;
      }
      const onAbort = (): void => {
        this.parked.delete(sessionId);
        resolve(false);
      };
      signal.addEventListener("abort", onAbort, { once: true });
      this.parked.set(sessionId, (): void => {
        signal.removeEventListener("abort", onAbort);
        resolve(true);
      });
    });
  }

  /** The screen now shows `sessionId` (the Gateway already took the switch): wake its monitor. */
  returned(sessionId: string): void {
    this.sessionOnScreen = sessionId;
    const wake = this.parked.get(sessionId);
    this.parked.delete(sessionId);
    wake?.();
  }
}

export function sleepAbortable(ms: number, signal: AbortSignal): Promise<boolean> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve(false);
      return;
    }
    const timer = setTimeout(() => {
      signal.removeEventListener("abort", onAbort);
      resolve(true);
    }, ms);
    const onAbort = (): void => {
      clearTimeout(timer);
      resolve(false);
    };
    signal.addEventListener("abort", onAbort, { once: true });
  });
}

/**
 * Monitor live events and gap/ended transitions for an additional attached session tab (F4 / R26 / R27).
 */
export async function monitorExtraSession(params: {
  readonly extra: ExtraSessionState;
  readonly port: SessionAttachmentPort;
  readonly status: ShimStatusController;
  readonly trace: CompositionTrace;
  readonly signal: AbortSignal;
  readonly isPluginWitnessActive: () => boolean;
  readonly handoffs: LiveFollowHandoffs;
  /** Follows the tab's running turn, so a stop names it (R46). */
  readonly driving?: SessionTurnFollower;
}): Promise<void> {
  const { extra, port, status, trace, signal, isPluginWitnessActive } = params;
  while (!signal.aborted) {
    let reconnect = false;
    let handedOff = false;
    try {
      while (!signal.aborted) {
        const next = await extra.reader.read();
        if (signal.aborted) return;
        if (next.done) {
          reconnect = true;
          break;
        }
        if (next.value.kind === "gap") {
          trace({
            kind: "attachment-gap",
            sessionId: extra.sessionId,
            reason: next.value.reason,
          });
          if (next.value.reason === "eventTooLarge") {
            status.markSessionStale(extra.sessionId, "oversized-gateway-event", false);
            return;
          }
          reconnect = true;
          break;
        }
        if (next.value.kind === "ended" && next.value.reason === "closed") {
          // Gap C: the follow moved to the session on the screen. Return reloads this tab.
          trace({ kind: "live-follow-handed-off", sessionId: extra.sessionId });
          status.markSessionStale(extra.sessionId, LIVE_FOLLOW_MOVED, false);
          if (!(await params.handoffs.untilReturned(extra.sessionId, signal))) return;
          handedOff = true;
          reconnect = true;
          break;
        }
        if (next.value.kind !== "event") {
          trace({
            kind: "attachment-ended",
            sessionId: extra.sessionId,
            reason: next.value.kind,
          });
          status.markSessionStale(extra.sessionId, "gateway-observation-ended", false);
          return;
        }
        const applied = extra.projection.apply(next.value.event);
        if (applied.kind === "accepted" && applied.event.kind === "turn") {
          params.driving?.noteTurn(extra.sessionId, applied.event.status, applied.event.turnId);
        }
        if (applied.kind === "invalidated") {
          status.markSessionStale(extra.sessionId, "cursor-invalidated", false);
          return;
        }
        // A change of a session off the screen is never published: its tab is marked stale (R39).
        if (applied.kind === "accepted" && status.admitLiveChange(extra.sessionId)) {
          const needsReplace =
            applied.event.kind === "entry" &&
            applied.event.entry.kind === "assistant" &&
            applied.event.entry.isLastTextPart === false &&
            extra.gate.hasLoadedMessage(applied.event.entry.id);
          const replaceWait =
            needsReplace && applied.event.kind === "entry"
              ? extra.gate.waitForMessageReplacement(applied.event.entry.id)
              : undefined;
          extra.gate.onLiveEvent(applied.event);
          if (replaceWait !== undefined) {
            await replaceWait;
            await Bun.sleep(20);
          }
          if (
            isPluginWitnessActive() &&
            !extra.gate.hasActiveUnwitnessedBody() &&
            !extra.gate.isPositionFrozen() &&
            applied.event.cursor.sequence > extra.gate.getConfirmedPosition()
          ) {
            void extra.gate.issueBatchMarker({
              rangeStart: extra.gate.getConfirmedPosition(),
              rangeEnd: applied.event.cursor.sequence,
              expectedSnapshot: extra.gate.currentExpectedSnapshot(),
            });
          }
        }
      }
    } catch (error) {
      if (signal.aborted) return;
      const message = error instanceof Error ? error.message : String(error);
      trace({ kind: "attachment-error", sessionId: extra.sessionId, message });
      reconnect = true;
    }
    if (!reconnect || signal.aborted) return;
    await extra.reader.cancel().catch((): void => {});
    // A gap or failure closes the attachment and backs off. A handoff return opens again at
    // once (the switch margin, D19), and leaves the old attachment open: its observation has
    // ended and it carries only page reads, such as a reload started while the tab was away,
    // which finish rather than being cut (R39).
    if (!handedOff) {
      extra.attachment.close();
      if (!(await sleepAbortable(150, signal))) return;
    }
    try {
      const reopened = await port.open(extra.sessionId);
      if (signal.aborted) {
        if (reopened.kind === "attached") reopened.attachment.close();
        return;
      }
      if (reopened.kind !== "attached") {
        status.markSessionStale(extra.sessionId, "gateway-reopen-denied", false);
        return;
      }
      const nextReader = reopened.attachment.observations.getReader();
      const nextInitial = await nextReader.read();
      if (signal.aborted || nextInitial.done || nextInitial.value.kind !== "snapshot") {
        reopened.attachment.close();
        await nextReader.cancel().catch((): void => {});
        return;
      }
      extra.attachment = reopened.attachment;
      extra.reader = nextReader;
      extra.pageReader = reopened.attachment.pageReader;
      extra.projection = new SessionProjection(nextInitial.value.snapshot);
      extra.gate.markTextUnsafeForDelta();
      // R46: a stop waits for the turn to be named again; R43: ask, never resend.
      params.driving?.forgetRunningTurn(extra.sessionId);
      void params.driving?.recheckUnknownCommands();
      status.markSessionStale(extra.sessionId, "gateway-catching-up", true);
    } catch {
      status.markSessionStale(extra.sessionId, "gateway-reconnect-failed", false);
      return;
    }
  }
}
