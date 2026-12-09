import type { CompositionTrace } from "#app/launch/launch-transport";
import type { ShimStatusController } from "#app/opencode/open-code-shim";
import type { GatewayPageReader, SessionPublicationGate } from "#app/opencode/publication-gate";
import type {
  AttachmentObservation,
  SessionAttachment,
  SessionAttachmentPort,
} from "#app/session/session-attachment";
import { SessionProjection } from "#app/session/session-projection";

export interface ExtraSessionState {
  readonly sessionId: string;
  attachment: SessionAttachment;
  reader: ReadableStreamDefaultReader<AttachmentObservation>;
  pageReader: GatewayPageReader | undefined;
  projection: SessionProjection;
  readonly gate: SessionPublicationGate;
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
}): Promise<void> {
  const { extra, port, status, trace, signal, isPluginWitnessActive } = params;
  while (!signal.aborted) {
    let reconnect = false;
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
        if (applied.kind === "invalidated") {
          status.markSessionStale(extra.sessionId, "cursor-invalidated", false);
          return;
        }
        if (applied.kind === "accepted") {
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
    extra.attachment.close();
    await extra.reader.cancel().catch((): void => {});
    if (!(await sleepAbortable(150, signal))) return;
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
      status.markSessionStale(extra.sessionId, "gateway-catching-up", true);
    } catch {
      status.markSessionStale(extra.sessionId, "gateway-reconnect-failed", false);
      return;
    }
  }
}
