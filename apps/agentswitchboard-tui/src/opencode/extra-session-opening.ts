import type { GatewayPageReader, SessionPublicationGate } from "#app/opencode/publication-gate";
import type { ExtraSessionState } from "#app/opencode/render-monitors";
import { SessionProjection } from "#app/session/session-projection";
import type { AttachedSession, SessionAttachmentPort } from "#app/session/session-attachment";

/** Makes the publication gate of one session the screen serves. */
export type SessionGateFactory = (
  session: AttachedSession,
  epoch: bigint,
  pageReader: GatewayPageReader,
) => SessionPublicationGate;

/** A session beside the screen's first one, opened through the Gateway with its gate. */
export interface OpenedExtraSession {
  readonly session: AttachedSession;
  readonly gate: SessionPublicationGate;
  readonly state: ExtraSessionState;
}

/**
 * Opens one more session of the machine through the Gateway (`M11`): a tab the screen starts
 * with, or the session a fork made (R57). Its page reads go through whichever attachment is
 * current, so a reconnect that replaces the attachment keeps the gate's reads working. Throws
 * when the Gateway refuses the session or ends it before its first snapshot.
 */
export async function openExtraSession(
  port: SessionAttachmentPort,
  sessionId: string,
  createGate: SessionGateFactory,
): Promise<OpenedExtraSession> {
  const admission = await port.open(sessionId);
  if (admission.kind === "denied") throw new Error(`Session ${sessionId} is unavailable`);
  const attachment = admission.attachment;
  const reader = attachment.observations.getReader();
  const initial = await reader.read().catch((error: unknown): never => {
    attachment.close();
    throw error;
  });
  if (initial.done || initial.value.kind !== "snapshot" || initial.value.snapshot.session.id !== sessionId) {
    attachment.close();
    await reader.cancel().catch((): void => {});
    throw new Error(`Session ${sessionId} ended before its initial snapshot`);
  }
  const snapshot = initial.value.snapshot;
  let currentPageReader = attachment.pageReader;
  const pageReader: GatewayPageReader = {
    readPage(query, signal) {
      if (!currentPageReader) return Promise.reject(new Error("Extra gateway page reader is unavailable"));
      return currentPageReader.readPage(query, signal);
    },
  };
  const gate = createGate(snapshot.session, snapshot.cursor.epoch, pageReader);
  return {
    session: snapshot.session,
    gate,
    state: {
      sessionId: snapshot.session.id,
      attachment,
      reader,
      get pageReader() {
        return currentPageReader;
      },
      set pageReader(next) {
        currentPageReader = next;
      },
      projection: new SessionProjection(snapshot),
      gate,
    },
  };
}
