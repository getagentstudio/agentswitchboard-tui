import { expect, test } from "bun:test";
import { OpenCodeStream } from "#app/opencode/open-code-stream";
import { SessionPublicationGate } from "#app/opencode/publication-gate";
import {
  LIVE_FOLLOW_MOVED,
  LiveFollowHandoffs,
  monitorExtraSession,
} from "#app/opencode/render-monitors";
import { createShimStatusController } from "#app/opencode/shim-status-controller";
import type {
  AttachedSession,
  AttachmentAdmission,
  AttachmentObservation,
} from "#app/session/session-attachment";
import { SessionProjection } from "#app/session/session-projection";

/**
 * Gap C: the link holds one live follow, so observing the session on the screen ends the follow
 * of a tab the screen left with `closed`. That handoff must not read as a lost link: the tab is
 * marked stale, waits, and opens its observation again when the screen returns to it.
 */

const sessionB: AttachedSession = {
  id: "ses_b",
  title: "Tab B",
  workspace: { directory: "/handoff", projectId: "prj_handoff", name: "handoff" },
  created: 1_700_000_000_000,
};

const snapshotOfB = {
  session: sessionB,
  cursor: { epoch: 1n, sequence: 5n },
  entries: [],
};

/** An observation that hands out `observations`, then stays open until closed. */
function observation(...observations: readonly AttachmentObservation[]): {
  readonly stream: ReadableStream<AttachmentObservation>;
  readonly end: () => void;
} {
  let end: () => void = (): void => {};
  const stream = new ReadableStream<AttachmentObservation>({
    start: (controller): void => {
      for (const next of observations) controller.enqueue(next);
      end = (): void => controller.close();
    },
  });
  return { stream, end };
}

/** Tab B's monitor whose first observation ends with `reason`; records re-opens and stale marks. */
function monitorEndingWith(reason: "closed" | "lost") {
  const traces: Readonly<Record<string, unknown>>[] = [];
  const stale: string[] = [];
  const opened: string[] = [];
  const lifetime = new AbortController();
  const handoffs = new LiveFollowHandoffs();
  const events = new OpenCodeStream((): void => {}, { directory: "/handoff" });
  const status = createShimStatusController({
    events,
    trace: (event) => traces.push(event),
    refusedWriteCount: () => 0,
  });
  const caughtUp = Promise.withResolvers<void>();
  const markStale = status.markSessionStale;
  status.markSessionStale = (sessionId, staleReason, refreshNow): void => {
    stale.push(staleReason);
    if (staleReason === "gateway-catching-up") caughtUp.resolve();
    markStale(sessionId, staleReason, refreshNow);
  };
  const first = observation({ kind: "ended", reason });
  const reopened = observation({ kind: "snapshot", snapshot: snapshotOfB });
  const monitoring = monitorExtraSession({
    extra: {
      sessionId: "ses_b",
      attachment: { observations: first.stream, close: () => {} },
      reader: first.stream.getReader(),
      pageReader: undefined,
      projection: new SessionProjection(snapshotOfB),
      gate: new SessionPublicationGate({
        now: () => 0,
        sessionId: "ses_b",
        sessionTitle: sessionB.title,
        binding: { machineId: "m", consumerId: "c", linkId: "l", attachmentId: "a", historyId: "h" },
        pageReader: { readPage: () => Promise.reject(new Error("no page in this check")) },
        channel: {
          enabled: () => false,
          emitBegin: () => {},
          emitCheck: () => {},
          emitStale: () => {},
          publishLiveEvent: () => {},
        },
      }),
    },
    port: {
      open: async (sessionId): Promise<AttachmentAdmission> => {
        opened.push(sessionId);
        return { kind: "attached", attachment: { observations: reopened.stream, close: reopened.end } };
      },
    },
    status,
    trace: (event) => traces.push(event),
    signal: lifetime.signal,
    isPluginWitnessActive: () => false,
    handoffs,
  });
  return {
    status,
    stale,
    opened,
    traces,
    handoffs,
    /** Settles once the tab's observation opened again and its reload was asked for. */
    reopened: caughtUp.promise,
    monitoring,
    handedOff: (): boolean => traces.some((trace) => trace.kind === "live-follow-handed-off"),
    async close(): Promise<void> {
      lifetime.abort();
      reopened.end();
      await monitoring;
    },
  };
}

/** Lets `turns` turns of the event loop pass. */
async function loopTurns(turns: number): Promise<void> {
  for (let turn = 0; turn < turns; turn++) {
    await new Promise<void>((resolve) => setImmediate(resolve));
  }
}

test("a follow handed to the session on the screen marks the tab stale, keeps the link connected, and reopens on return", async (): Promise<void> => {
  // Arrange
  const tab = monitorEndingWith("closed");

  // Act: the handoff arrives; the screen stays away for a while, then returns to B.
  await loopTurns(20);
  const openedWhileAway = [...tab.opened];
  tab.handoffs.returned("ses_b");
  await tab.reopened;

  // Assert
  expect(tab.handedOff()).toBe(true);
  expect(tab.stale).toEqual([LIVE_FOLLOW_MOVED, "gateway-catching-up"]);
  expect(tab.status.getStatus().link).toEqual({ kind: "connected" });
  expect(openedWhileAway).toEqual([]);
  expect(tab.opened).toEqual(["ses_b"]);
  await tab.close();
});

test("an observation that ended as lost is not a handoff: no wait for the screen, and no reopen as one", async (): Promise<void> => {
  // Arrange
  const tab = monitorEndingWith("lost");

  // Act
  await tab.monitoring;

  // Assert
  expect(tab.handedOff()).toBe(false);
  expect(tab.stale).toEqual(["gateway-observation-ended"]);
  expect(tab.opened).toEqual([]);
  await tab.close();
});
